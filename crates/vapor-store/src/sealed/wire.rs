// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    Reader, Writer, bytes,
    crypto::{self, INVALID},
    digest,
    group::replica,
    hex,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use vapor_device::{Hash, Hlc};
use zeroize::Zeroizing;

const MAX_CLEAR: usize = 4096;
const MAX_COUNTER: u64 = (1 << 53) - 1;
const CAPABILITY: &str = "sealed-sync-v1";

/// Allocate once when creating a private record. Retain the opaque key in the
/// local mapping even when the title, folder, or project is renamed.
pub fn new_key() -> Result<String, String> {
    Ok(hex(Hash(*crypto::random()?)))
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub namespace: String,
    pub table_name: String,
    pub pk: String,
    pub col_name: String,
    pub col_hlc: String,
    pub blob_refs: Vec<String>,
}

impl Field {
    // No arbitrary columns, SQL identifiers, file names or host identity in
    // routing metadata. Multi-part values are sealed as a single register.
    pub fn validate(&self, author: &str) -> Result<(), String> {
        let known = matches!(
            (self.table_name.as_str(), self.col_name.as_str()),
            ("mission", "note" | "title" | "attachment")
                | ("session", "alias" | "facet")
                | ("forum_thread", "title" | "attachment")
                | ("forum_answer", "revision" | "selection")
                | ("forum_post", "body" | "attachment")
                | ("file", "manifest")
        );
        if !known
            || self.namespace != "personal"
            || !digest(&self.pk)
            || Hlc::parse(&self.col_hlc).is_none()
            || !self
                .col_hlc
                .ends_with(&hex(Hash::of(author.as_bytes()))[..16])
            || self.blob_refs.len() > 64
            || !self.blob_refs.iter().all(|h| digest(h))
            || !self.blob_refs.windows(2).all(|w| w[0] < w[1])
            || (!self.blob_refs.is_empty()
                && !matches!(self.col_name.as_str(), "attachment" | "manifest"))
        {
            return Err(INVALID.into());
        }
        Ok(())
    }

    // spec[impl crypto.sync.opaque-keys-and-blobs]
    // References belong to this field version. Replacing a sibling field
    // changes neither this encoding nor its AEAD tag.
    fn aad(&self, group: &str, epoch: &str) -> Vec<u8> {
        bytes((
            "vapor.column.v1",
            group,
            epoch,
            &self.namespace,
            &self.table_name,
            &self.pk,
            &self.col_name,
            &self.col_hlc,
            &self.blob_refs,
        ))
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub group_id: String,
    pub key_epoch: String,
    pub head: String,
    pub author: String,
    pub ictr: u64,
    pub prev: String,
    pub field: Field,
    pub ciphertext: String,
    pub sig: String,
}

impl Item {
    fn validate(&self) -> Result<(), String> {
        if !digest(&self.group_id)
            || !digest(&self.key_epoch)
            || !digest(&self.head)
            || self.author.len() != 30
            || !digest(&self.prev)
            || !(1..=MAX_COUNTER).contains(&self.ictr)
            || (self.ictr == 1) != (self.prev == hex(Hash::EMPTY))
            || self.ciphertext.len() > (MAX_CLEAR + 28).div_ceil(3) * 4
            || self.sig.len() != 86
        {
            return Err(INVALID.into());
        }
        self.field.validate(&self.author)
    }

    /// The signature covers routing, the complete field and the writer chain.
    /// Use a positional tuple of ASCII strings and exact integers in both runtimes.
    pub(super) fn signing_bytes(&self) -> Vec<u8> {
        let f = &self.field;
        bytes((
            "vapor.item.v1",
            &self.group_id,
            &self.key_epoch,
            &self.head,
            &self.author,
            self.ictr,
            &self.prev,
            &f.namespace,
            &f.table_name,
            &f.pk,
            &f.col_name,
            &f.col_hlc,
            &f.blob_refs,
            &self.ciphertext,
        ))
    }

    pub fn hash(&self) -> String {
        let mut bytes = self.signing_bytes();
        bytes.extend_from_slice(self.sig.as_bytes());
        hex(Hash::of(&bytes))
    }
}

impl Writer<'_> {
    // spec[impl crypto.sync.column-sealed]
    pub fn seal(&self, field: Field, clear: &[u8], ictr: u64, prev: &str) -> Result<Item, String> {
        if clear.len() > MAX_CLEAR || !digest(prev) || !(1..=MAX_COUNTER).contains(&ictr) {
            return Err(INVALID.into());
        }
        let author = self.author();
        field.validate(&author)?;
        let group_id = self.group_id();
        let key_epoch = self.key_epoch();
        let key = self
            .0
            .key(self.0.chain.head().epoch_id(), &field.namespace, "column")?;
        let aad = field.aad(&group_id, &key_epoch);
        let ciphertext = B64.encode(crypto::encrypt(&key, &aad, clear)?);
        let mut item = Item {
            group_id,
            key_epoch,
            head: self.head(),
            author,
            ictr,
            prev: prev.into(),
            field,
            ciphertext,
            sig: String::new(),
        };
        item.sig = B64.encode(self.0.device.sign(&item.signing_bytes()).0);
        item.validate()?;
        Ok(item)
    }

    pub fn matches(&self, item: &Item, clear: &[u8]) -> Result<bool, String> {
        if item.head != self.head() || item.author != self.author() {
            return Err(INVALID.into());
        }
        Ok(self.0.open(item)?.as_slice() == clear)
    }

    pub fn advertise(&self) -> Advertisement {
        let mut adv = Advertisement {
            group_id: self.group_id(),
            head: self.head(),
            author: self.author(),
            capability: CAPABILITY.to_owned(),
            sig: String::new(),
        };
        adv.sig = B64.encode(self.0.device.sign(&adv.signing_bytes()).0);
        adv
    }
}

impl Reader<'_> {
    /// Checks who signed this exact item at the named point in the group.
    /// A receiver must also check predecessor continuity and all removal cuts
    /// before making a historical value visible. The journal does both.
    pub fn authenticate(&self, item: &Item) -> Result<(), String> {
        item.validate()?;
        let version = self.version(&item.head).ok_or(INVALID)?;
        if item.group_id != self.group_id() || item.key_epoch != hex(version.epoch_id()) {
            return Err(INVALID.into());
        }
        let member = version
            .active()
            .find(|m| m.device.as_str() == item.author && replica(m))
            .ok_or(INVALID)?;
        let signature = B64.decode(&item.sig).map_err(|_| INVALID)?;
        UnparsedPublicKey::new(&ED25519, member.sign.0)
            .verify(&item.signing_bytes(), &signature)
            .map_err(|_| INVALID)?;
        Ok(())
    }

    pub fn open(&self, item: &Item) -> Result<Zeroizing<Vec<u8>>, String> {
        self.authenticate(item)?;
        if let Some((n, h)) = self.freeze(&item.author)
            && (item.ictr > n || (item.ictr == n && item.hash() != h))
        {
            return Err(INVALID.into());
        }
        let key = self.key(
            self.version(&item.head).ok_or(INVALID)?.epoch_id(),
            &item.field.namespace,
            "column",
        )?;
        let aad = item.field.aad(&item.group_id, &item.key_epoch);
        let cipher = B64.decode(&item.ciphertext).map_err(|_| INVALID)?;
        if cipher.len() > MAX_CLEAR + 28 {
            return Err(INVALID.into());
        }
        crypto::decrypt(&key, &aad, &cipher)
    }

    // spec[impl sync.sealed.companion-cutover]
    /// An idle or windowed replica is still a member. Consent is specific to
    /// this group head. Never infer a capability from an empty cursor set.
    pub fn all_support_sealing(&self, members: &[Advertisement]) -> bool {
        let active = self.chain.head();
        if active.active().count() != members.len() || members.is_empty() {
            return false;
        }
        active.active().all(|m| {
            members.iter().any(|adv| {
                adv.capability == CAPABILITY
                    && adv.author == m.device.as_str()
                    && adv.group_id == self.group_id()
                    && adv.head == self.head()
                    && adv.sig.len() == 86
                    && B64.decode(&adv.sig).is_ok_and(|sig| {
                        UnparsedPublicKey::new(&ED25519, m.sign.0)
                            .verify(&adv.signing_bytes(), &sig)
                            .is_ok()
                    })
            })
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Advertisement {
    pub group_id: String,
    pub head: String,
    pub author: String,
    pub capability: String,
    pub sig: String,
}

impl Advertisement {
    fn signing_bytes(&self) -> Vec<u8> {
        bytes((
            "vapor.sync.capability.v1",
            &self.group_id,
            &self.head,
            &self.author,
            &self.capability,
        ))
    }
}
