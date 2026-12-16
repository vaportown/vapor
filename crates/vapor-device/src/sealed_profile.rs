// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The personal sync subset of signed device groups. The client and the
//! Wasm verifier consume the same records, capabilities, and limits.

use crate::{Cap, Chain, Change, Hash, ServedAt, ServedVersion, Signer, Verified, verify_fetch};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt::Write;

pub const LIMIT: usize = 96 * 1024;
const XWING_BOX: usize = 1120 + 12 + 32 + 16;

fn hex(bytes: &[u8; 32]) -> String {
    let mut text = String::with_capacity(64);
    for b in bytes {
        write!(text, "{b:02x}").expect("writing to String");
    }
    text
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    record: String,
    #[serde(default)]
    advertisements: Vec<Advertisement>,
}

pub const CAPABILITY: &str = "sealed-sync-v1";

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
    pub fn signing_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&(
            "vapor.sync.capability.v1",
            &self.group_id,
            &self.head,
            &self.author,
            &self.capability,
        ))
        .expect("fixed tuple of strings")
    }
}

// spec[impl sync.sealed.companion-cutover]
pub fn supports_all(head: &Verified, ads: &[Advertisement]) -> bool {
    let group = hex(&head.group_id().0);
    let anchor = hex(&head.hash().0);
    !ads.is_empty()
        && head.active().count() == ads.len()
        && head.active().all(|member| {
            let id = member.device.as_str();
            ads.iter().any(|ad| {
                ad.group_id == group
                    && ad.head == anchor
                    && ad.author == id
                    && ad.capability == CAPABILITY
                    && ad.sig.len() == 86
                    && B64.decode(&ad.sig).is_ok_and(|sig| {
                        UnparsedPublicKey::new(&ED25519, member.sign.0)
                            .verify(&ad.signing_bytes(), &sig)
                            .is_ok()
                    })
            })
        })
}

#[derive(Default)]
pub struct Replay {
    chain: Option<Chain>,
    bytes: usize,
    cutoff: bool,
}

impl Replay {
    // The verifier checks parent hashes, exact sequence, canonical bytes,
    // signatures, entitlement, membership, boxes, and removal cascades.
    // Served time is not used by any allowed change.
    fn check(&self, record: &str) -> Option<Chain> {
        let packet = ServedVersion {
            record: record.as_bytes(),
            at: ServedAt(0),
        };
        let Some(parent) = &self.chain else {
            return Chain::start(packet).ok();
        };
        let fetched = verify_fetch(parent, &[packet]);
        (fetched.applied == 1 && fetched.stopped.is_none()).then_some(fetched.chain)
    }

    // spec[impl crypto.device.hybrid-box]
    pub fn accept(&mut self, wire: &[u8]) -> Option<Vec<u8>> {
        if !(1..=LIMIT).contains(&wire.len()) {
            return None;
        }
        let packet: Packet = serde_json::from_slice(wire).ok()?;
        let chain = self.check(&packet.record)?;
        let head = chain.head();
        let v = head.version();
        let Signer::Device(signer) = &v.signer else {
            return None;
        };
        let active = head.active().count();
        if !(1..=8).contains(&active)
            || v.members.len() > 16
            || !head
                .active()
                .any(|m| m.device == *signer && m.caps.contains(&Cap::Approves))
            || !v.recovery.boxk.is_post_quantum()
            || v.epoch.commit == Hash::EMPTY
            || v.epoch.boxes.iter().any(|(_, b)| b.0.len() != XWING_BOX)
        {
            return None;
        }
        // Even if this admission is the last non-removal, a surviving approver
        // can remove every other active device one at a time.
        let reserve = active - 1;
        if self.bytes + wire.len() + reserve * LIMIT > 1024 * 1024
            || chain.versions().len() + reserve > 32
        {
            return None;
        }
        if v.epoch.eid.is_none()
            && self.chain.as_ref().is_some_and(|old| {
                old.versions()
                    .iter()
                    .any(|a| a.version().epoch.commit == v.epoch.commit)
            })
        {
            return None;
        }
        for (i, member) in v.members.iter().enumerate() {
            if member.presence.is_some()
                || !member.boxk.is_post_quantum()
                || member.sign == v.recovery.sign
                || member.boxk == v.recovery.boxk
                || v.members[..i]
                    .iter()
                    .any(|m| m.sign == member.sign || m.boxk == member.boxk)
                || !member.caps.iter().all(|c| {
                    matches!(
                        c,
                        Cap::AppKeys | Cap::Approves | Cap::FullReplica | Cap::PartialReplica
                    )
                })
                || !member
                    .caps
                    .iter()
                    .any(|c| matches!(c, Cap::FullReplica | Cap::PartialReplica))
            {
                return None;
            }
        }
        let prove = match &v.change {
            Change::Genesis | Change::Rotate => None,
            Change::Add {
                transcript, adopts, ..
            } if adopts.is_empty() && *transcript != Hash::EMPTY => self.cutoff.then_some(head),
            Change::Remove { keep, .. } if keep.is_empty() => None,
            Change::LegacyOff if !self.cutoff => Some(self.chain.as_ref()?.head()),
            _ => return None,
        };
        let ads = &packet.advertisements;
        if prove.map_or(!ads.is_empty(), |view| !supports_all(view, ads)) {
            return None;
        }
        let legacy_off = self.cutoff || matches!(v.change, Change::LegacyOff);
        let authors: Vec<_> = head
            .active()
            .map(|m| {
                let name = m.device.as_str();
                json!({
                    "author": name, "signKey": hex(&m.sign.0),
                    "fullReplica": m.caps.contains(&Cap::FullReplica),
                    "approves": m.caps.contains(&Cap::Approves),
                    "stampSuffix": &hex(&Hash::of(name.as_bytes()).0)[..16]
                })
            })
            .collect();
        let mut freezes = vec![];
        for item in chain.versions() {
            if let Change::Remove { freeze, .. } = &item.version().change {
                for cut in freeze {
                    if (cut.ictr == 0) != (cut.ihash == Hash::EMPTY) {
                        return None;
                    }
                    freezes.push(json!({
                        "author": cut.device.as_str(), "ictr": cut.ictr, "ihash": hex(&cut.ihash.0)
                    }));
                }
            }
        }
        let output = serde_json::to_vec(&json!({
            "groupId":hex(&chain.group_id().0),"head":hex(&head.hash().0),
            "epoch":hex(&head.epoch_id().0),"version":v.v,"legacyOff":legacy_off,
            "signer":signer.as_str(),"authors":authors,"freezes":freezes
        }))
        .ok()?;
        self.chain = Some(chain);
        self.bytes += wire.len();
        self.cutoff = legacy_off;
        Some(output)
    }
}

/// Replay a complete history. Any invalid packet aborts the import. The
/// caller must authenticate the expected group and head independently.
/// No valid prefix, even a signed one, can substitute for the full history.
pub fn sealed_chain(packets: &[&[u8]]) -> Option<Chain> {
    if !(1..=32).contains(&packets.len()) {
        return None;
    }
    let mut replay = Replay::default();
    for packet in packets {
        replay.accept(packet)?;
    }
    if !replay.cutoff {
        return None;
    }
    replay.chain
}
