// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::crypto::{self, DeviceKeys, INVALID, Secret};
use super::{bytes, hex};
use std::collections::BTreeMap;
use vapor_device::{BoxKey, BoxName, Cap, Chain, Change, DeviceId, Hash, Member, Verified};
use zeroize::Zeroizing;

/// Membership is checked against the pinned head before a reader can obtain
/// any historical key. An old backup cannot supply a newer epoch box.
pub struct Reader<'a> {
    pub(super) chain: &'a Chain,
    pub(super) access: super::pairing::Access,
    pub(super) device: &'a DeviceKeys,
    pub(super) secrets: BTreeMap<Hash, Secret>,
    freezes: BTreeMap<String, (u64, String)>,
}

pub struct Writer<'a>(pub(super) Reader<'a>);

pub(super) fn box_context(
    group: Hash,
    parent: Option<Hash>,
    v: u64,
    commitment: Hash,
    key: &BoxKey,
) -> Vec<u8> {
    bytes((
        "vapor.epoch.xwing.v1",
        hex(group),
        parent.map(hex),
        v,
        hex(commitment),
        hex(Hash::of(key.as_bytes())),
    ))
}

pub(super) fn replica(member: &Member) -> bool {
    member.caps.contains(&Cap::FullReplica) || member.caps.contains(&Cap::PartialReplica)
}

pub(super) fn freezes(chain: &Chain) -> BTreeMap<String, (u64, String)> {
    let mut freezes = BTreeMap::new();
    for verified in chain.versions() {
        let version = verified.version();
        if let Change::Remove { freeze, .. }
        | Change::Replace { freeze, .. }
        | Change::Refound { freeze, .. } = &version.change
        {
            for f in freeze {
                freezes.insert(f.device.as_str().into(), (f.ictr, hex(f.ihash)));
            }
        }
        for device in verified.frozen_at_zero() {
            freezes.insert(device.as_str().into(), (0, hex(Hash::EMPTY)));
        }
    }
    freezes
}

pub(super) fn legacy_ended(chain: &Chain) -> bool {
    chain
        .versions()
        .iter()
        .any(|v| matches!(v.version().change, Change::LegacyOff))
}

impl<'a> Reader<'a> {
    pub fn new(chain: &'a Chain, device: &'a DeviceKeys) -> Result<Self, String> {
        let id = device.device();
        let current = chain.head();
        if !current.active().any(|m| m.device == id && replica(m))
            || current.active().any(|m| !m.boxk.is_post_quantum())
            || !current.version().recovery.boxk.is_post_quantum()
        {
            return Err(INVALID.into());
        }
        let freezes = freezes(chain);
        let mut secrets = BTreeMap::new();
        for verified in chain.versions() {
            let version = verified.version();
            let epoch = &version.epoch;
            for (name, sealed) in &epoch.boxes {
                if matches!(name, BoxName::Device(recipient) if *recipient == id) {
                    let group = if version.parent.is_none() {
                        Hash::EMPTY
                    } else {
                        chain.group_id()
                    };
                    let context = box_context(
                        group,
                        version.parent,
                        version.v,
                        epoch.commit,
                        &device.box_key(),
                    );
                    let secret = device.unbox(&context, sealed, epoch.commit)?;
                    secrets.insert(verified.epoch_id(), secret);
                }
            }
        }
        if !secrets.contains_key(&current.epoch_id()) {
            return Err(INVALID.into());
        }
        Ok(Self {
            chain,
            access: super::pairing::Access::Local,
            device,
            secrets,
            freezes,
        })
    }

    pub fn group_id(&self) -> String {
        hex(self.chain.group_id())
    }
    pub fn key_epoch(&self) -> String {
        hex(self.chain.head().epoch_id())
    }
    pub fn head(&self) -> String {
        hex(self.chain.head().hash())
    }
    pub fn author(&self) -> String {
        self.device.device().as_str().to_owned()
    }

    pub(super) fn version(&self, head: &str) -> Option<&Verified> {
        self.chain
            .versions()
            .iter()
            .rev()
            .find(|v| hex(v.hash()) == head)
    }

    pub fn extends(&self, prior_head: &str) -> bool {
        self.version(prior_head).is_some()
    }

    // spec[impl sync.sealed.companion-cutover]
    pub fn legacy_ended(&self) -> bool {
        legacy_ended(self.chain)
    }

    pub fn freeze(&self, author: &str) -> Option<(u64, String)> {
        self.freezes.get(author).cloned()
    }

    pub fn required_freezes(&self) -> Vec<(String, u64, String)> {
        self.freezes
            .iter()
            .map(|(k, (n, h))| (k.clone(), *n, h.clone()))
            .collect()
    }

    pub(super) fn key(
        &self,
        epoch: Hash,
        namespace: &str,
        purpose: &str,
    ) -> Result<Secret, String> {
        let key = self.secrets.get(&epoch).ok_or(INVALID)?;
        crypto::derive(
            &key[..],
            &bytes((
                "vapor.sync.key.v1",
                self.group_id(),
                hex(epoch),
                namespace,
                purpose,
            )),
        )
    }

    pub fn file_key(
        &self,
        group: [u8; 32],
        epoch: [u8; 32],
    ) -> Result<Zeroizing<[u8; 32]>, String> {
        if group != self.chain.group_id().0 {
            return Err(INVALID.into());
        }
        self.key(Hash(epoch), "personal", "file-wrap")
    }

    pub fn group_and_epoch(&self) -> ([u8; 32], [u8; 32]) {
        (self.chain.group_id().0, self.chain.head().epoch_id().0)
    }

    pub fn full_replica(&self, device: &DeviceId) -> bool {
        self.chain
            .head()
            .active()
            .any(|m| m.device == *device && m.caps.contains(&Cap::FullReplica))
    }

    pub fn other_full_replica(&self, sign_key: [u8; 32]) -> bool {
        self.device.sign_key().0 != sign_key
            && self
                .chain
                .head()
                .active()
                .any(|m| m.sign.0 == sign_key && m.caps.contains(&Cap::FullReplica))
    }

    /// Called after verifying the complete local copy and the challenged
    /// root's generation. This key cannot issue receipts for arbitrary bytes.
    pub fn sign_full_copy(
        &self,
        group: [u8; 32],
        epoch: [u8; 32],
        transfer: [u8; 32],
        root: [u8; 32],
        generation: [u8; 16],
        nonce: [u8; 32],
    ) -> Result<([u8; 32], [u8; 64]), String> {
        if !self.full_replica(&self.device.device())
            || group != self.chain.group_id().0
            || !self.secrets.contains_key(&Hash(epoch))
        {
            return Err(INVALID.into());
        }
        let body = [
            b"vapor/sealed-files/full-replica/v1".as_slice(),
            &group,
            &epoch,
            &transfer,
            &root,
            &generation,
            &nonce,
        ]
        .concat();
        Ok((self.device.sign_key().0, self.device.sign(&body).0))
    }
}

impl<'a> Writer<'a> {
    pub fn new(chain: &'a Chain, device: &'a DeviceKeys) -> Result<Self, String> {
        Ok(Self(Reader::new(chain, device)?))
    }
    pub fn reader(&self) -> &Reader<'a> {
        &self.0
    }
    pub fn group_id(&self) -> String {
        self.0.group_id()
    }
    pub fn key_epoch(&self) -> String {
        self.0.key_epoch()
    }
    pub fn head(&self) -> String {
        self.0.head()
    }
    pub fn author(&self) -> String {
        self.0.author()
    }
    pub fn stamp_suffix(&self) -> String {
        hex(Hash::of(self.author().as_bytes()))[..16].to_owned()
    }
}
