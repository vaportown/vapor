// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One block layout for durable files and expiring preview ranges. The two
//! purposes cannot share a key or authenticated context, even for one ID.

use super::{Digest, Epoch, Error, MAX_REFS, Object, PREVIEW_BLOCK, Result, SYNC_BLOCK};
use crate::DEFAULT_MAX_BYTES;
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce},
    digest, hkdf,
    rand::{SecureRandom, SystemRandom},
};
use zeroize::Zeroizing;

const DOMAIN: &[u8] = b"vapor/sealed-files/v1";
pub(super) const OVERHEAD: usize = aead::NONCE_LEN + 16;
pub(super) const ROOT: &[u8] = b"root";
pub(super) const PAGE: &[u8] = b"page";
const FILE: &[u8] = b"file-block";
const PREVIEW: &[u8] = b"preview-block";

pub(super) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Storage)?;
    Ok(bytes)
}

pub(super) fn file_key() -> Result<Zeroizing<Digest>> {
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut *key)
        .map_err(|_| Error::Storage)?;
    Ok(key)
}

pub(super) fn sha256(bytes: &[u8]) -> Digest {
    digest::digest(&digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256")
}

impl Object {
    pub fn digest(&self) -> Digest {
        sha256(&self.bytes)
    }
    pub(super) fn validate(&self, expected: Digest, cap: usize) -> Result<()> {
        if !(OVERHEAD..=cap).contains(&self.bytes.len())
            || self.refs.len() > MAX_REFS
            || self.refs.windows(2).any(|p| p[0] >= p[1])
            || self.digest() != expected
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    pub epoch: Epoch,
    pub transfer: Digest,
}

// spec[impl crypto.at-rest.aes256]
impl Scope {
    fn key(self, secret: &Digest, purpose: &[u8]) -> Result<LessSafeKey> {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, DOMAIN).extract(secret);
        let info: &[&[u8]] = &[
            purpose,
            &self.epoch.group,
            &self.epoch.epoch,
            &self.transfer,
        ];
        let okm = prk
            .expand(info, &aead::AES_256_GCM)
            .map_err(|_| Error::Invalid)?;
        Ok(LessSafeKey::new(okm.into()))
    }

    // Fixed-width scope and length-prefixed fields give one unambiguous byte
    // representation. References are authenticated even when left outside
    // the sealed bytes so the object store can retain a complete live graph.
    // spec[impl crypto.sync.opaque-keys-and-blobs]
    fn aad(self, purpose: &[u8], fields: &[u8], refs: &[Digest]) -> Aad<Vec<u8>> {
        let mut aad = DOMAIN.to_vec();
        aad.extend_from_slice(&self.epoch.group);
        aad.extend_from_slice(&self.epoch.epoch);
        aad.extend_from_slice(&self.transfer);
        for bytes in [purpose, fields] {
            aad.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            aad.extend_from_slice(bytes);
        }
        aad.push(refs.len() as u8);
        for hash in refs {
            aad.extend_from_slice(hash);
        }
        Aad::from(aad)
    }

    pub fn seal(
        self,
        key: &Digest,
        purpose: &[u8],
        fields: &[u8],
        mut refs: Vec<Digest>,
        plain: &[u8],
    ) -> Result<Object> {
        if refs.len() > MAX_REFS {
            return Err(Error::Limit);
        }
        refs.sort_unstable();
        if refs.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::Invalid);
        }
        let iv = random()?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(plain.len() + OVERHEAD));
        bytes.extend_from_slice(&iv);
        bytes.extend_from_slice(plain);
        let tag = self
            .key(key, purpose)?
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(iv),
                self.aad(purpose, fields, &refs),
                &mut bytes[iv.len()..],
            )
            .map_err(|_| Error::Invalid)?;
        bytes.extend_from_slice(tag.as_ref());
        Ok(Object {
            bytes: std::mem::take(&mut *bytes),
            refs,
        })
    }

    pub fn open(
        self,
        key: &Digest,
        purpose: &[u8],
        fields: &[u8],
        object: &Object,
    ) -> Result<Zeroizing<Vec<u8>>> {
        if object.bytes.len() < OVERHEAD || object.refs.len() > MAX_REFS {
            return Err(Error::Invalid);
        }
        let (iv, cipher) = object.bytes.split_at(aead::NONCE_LEN);
        let mut buffer = Zeroizing::new(cipher.to_vec());
        let len = self
            .key(key, purpose)?
            .open_in_place(
                Nonce::try_assume_unique_for_key(iv).map_err(|_| Error::Invalid)?,
                self.aad(purpose, fields, &object.refs),
                &mut buffer,
            )
            .map_err(|_| Error::Invalid)?
            .len();
        buffer.truncate(len);
        Ok(buffer)
    }
}

pub(super) struct Blocks<'a> {
    scope: Scope,
    purpose: &'static [u8],
    id: &'a str,
    bytes: u64,
    size: u64,
    pub count: usize,
}

impl<'a> Blocks<'a> {
    pub fn file(scope: Scope, id: &'a str, bytes: u64, size: u64) -> Result<Self> {
        Self::new(scope, FILE, id, bytes, size)
    }

    pub fn preview(scope: Scope, id: &'a str, bytes: u64) -> Result<Self> {
        Self::new(scope, PREVIEW, id, bytes, PREVIEW_BLOCK as u64)
    }

    fn new(
        scope: Scope,
        purpose: &'static [u8],
        id: &'a str,
        bytes: u64,
        size: u64,
    ) -> Result<Self> {
        if bytes > DEFAULT_MAX_BYTES
            || size > SYNC_BLOCK as u64
            || !size.is_power_of_two()
            || id.len() > 128
        {
            return Err(Error::Limit);
        }
        let count = bytes.div_ceil(size).max(1) as usize;
        if count > MAX_REFS * MAX_REFS {
            return Err(Error::Limit);
        }
        Ok(Self {
            scope,
            purpose,
            id,
            bytes,
            size,
            count,
        })
    }

    pub fn length(&self, index: usize) -> Result<usize> {
        if index >= self.count {
            return Err(Error::Invalid);
        }
        Ok(self.size.min(self.bytes - index as u64 * self.size) as usize)
    }

    fn associated(&self, index: usize) -> Vec<u8> {
        let mut fields = Vec::new();
        for n in [index as u64, self.count as u64, self.size, self.bytes] {
            fields.extend_from_slice(&n.to_be_bytes());
        }
        fields.extend_from_slice(self.id.as_bytes());
        fields
    }

    pub fn seal(&self, secret: &Digest, index: usize, plain: &[u8]) -> Result<Object> {
        if plain.len() != self.length(index)? {
            return Err(Error::Invalid);
        }
        self.scope.seal(
            secret,
            self.purpose,
            &self.associated(index),
            Vec::new(),
            plain,
        )
    }

    pub fn open(
        &self,
        secret: &Digest,
        index: usize,
        object: &Object,
    ) -> Result<Zeroizing<Vec<u8>>> {
        if !object.refs.is_empty() || object.bytes.len() != self.length(index)? + OVERHEAD {
            return Err(Error::Invalid);
        }
        self.scope
            .open(secret, self.purpose, &self.associated(index), object)
    }
}
