// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Build the common personal-group changes and run them back through the
//! chain verifier. The authenticated pairing ceremony supplies the public
//! participant and transcript. A network response alone cannot join a device.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use vapor_device::{
    BoxKey, BoxName, Cap, Chain, Change, DeviceId, Epoch, Freeze, GroupVersion, Hash, Hlc, HostId,
    JoinVia, Member, RecoveryKeys, SealedBox, ServedAt, ServedVersion, SignKey, Signature, Signer,
    Status, Via, verify_fetch,
};

use super::{
    Advertisement, DeviceKeys, Reader, Writer, bytes,
    crypto::{self, INVALID},
    group::{box_context, replica},
    hex,
};

pub struct Participant {
    pub host: HostId,
    pub sign: SignKey,
    pub boxk: BoxKey,
    pub caps: Vec<Cap>,
}

impl Participant {
    fn member(self, via: Via, added_by: Option<DeviceId>, added_at: u64) -> Result<Member, String> {
        if !self.boxk.is_post_quantum() {
            return Err(INVALID.into());
        }
        let result = Member {
            device: DeviceId::from_keys(&self.sign, &self.boxk),
            host: self.host,
            sign: self.sign,
            boxk: self.boxk,
            presence: None,
            caps: self.caps,
            status: Status::Active,
            via,
            added_by,
            added_at,
        };
        if !replica(&result) {
            return Err(INVALID.into());
        }
        Ok(result)
    }
}

fn fresh(group: Hash, version: &GroupVersion) -> Result<Epoch, String> {
    if version.recovery_prev.is_some() || version.recovery_pending.is_some() {
        return Err(INVALID.into());
    }
    let key = crypto::random()?;
    let commit = crypto::commit(&key);
    let mut boxes = Vec::new();
    for (name, recipient) in version
        .members
        .iter()
        .filter(|m| m.status == Status::Active)
        .map(|m| (BoxName::Device(m.device.clone()), &m.boxk))
        .chain(std::iter::once((BoxName::Recovery, &version.recovery.boxk)))
    {
        let ctx = box_context(group, version.parent, version.v, commit, recipient);
        boxes.push((name, crypto::wrap(recipient, &ctx, &key)?));
    }
    Ok(Epoch {
        eid: None,
        commit,
        boxes,
    })
}

impl DeviceKeys {
    pub fn participant(&self, host: HostId, caps: Vec<Cap>) -> Participant {
        Participant {
            host,
            sign: self.sign_key(),
            boxk: self.box_key(),
            caps,
        }
    }

    pub fn found(
        &self,
        host: HostId,
        recovery: RecoveryKeys,
        hlc: Hlc,
        at: ServedAt,
    ) -> Result<Chain, String> {
        if recovery.sign == self.sign_key() || recovery.boxk == self.box_key() {
            return Err(INVALID.into());
        }
        let member = self
            .participant(
                host,
                vec![
                    Cap::AppKeys,
                    Cap::Approves,
                    Cap::FullReplica,
                    Cap::PartialReplica,
                ],
            )
            .member(Via::Genesis, None, 1)?;
        let mut version = GroupVersion {
            v: 1,
            parent: None,
            refound: 0,
            hlc,
            members: vec![member],
            recovery,
            recovery_pending: None,
            recovery_prev: None,
            epoch: Epoch {
                eid: None,
                commit: Hash::EMPTY,
                boxes: vec![],
            },
            change: Change::Genesis,
            seen: None,
            signer: Signer::Device(self.device()),
            cosig: None,
            sig: Signature([0; 64]),
        };
        version.epoch = fresh(Hash::EMPTY, &version)?;
        version.sig = self.sign(&version.signature_input(&Hash::EMPTY));
        Chain::start(ServedVersion {
            record: &version.encode(),
            at,
        })
        .map_err(|_| INVALID.into())
    }
}

impl Writer<'_> {
    fn advance(
        &self,
        change: Change,
        members: Vec<Member>,
        hlc: Hlc,
        at: ServedAt,
    ) -> Result<Chain, String> {
        let chain = self.0.chain;
        let parent = chain.head();
        let mut version = parent.version().clone();
        let group = parent.group_id();
        version.v = version.v.checked_add(1).ok_or(INVALID)?;
        version.parent = Some(parent.hash());
        version.signer = Signer::Device(self.0.device.device());
        version.cosig = None;
        version.seen = None;
        version.hlc = hlc;
        version.change = change;
        version.members = members;
        version.members.sort_by(|a, b| a.device.cmp(&b.device));
        version.epoch = match &version.change {
            Change::Add { device, .. } => {
                let recipient = &version
                    .members
                    .iter()
                    .find(|m| m.device == *device)
                    .ok_or(INVALID)?
                    .boxk;
                let commit = parent.version().epoch.commit;
                let ctx = box_context(group, version.parent, version.v, commit, recipient);
                let key = self.0.secrets.get(&parent.epoch_id()).ok_or(INVALID)?;
                let boxed = crypto::wrap(recipient, &ctx, key)?;
                Epoch {
                    eid: Some(parent.epoch_id()),
                    commit,
                    boxes: vec![(BoxName::Device(device.clone()), boxed)],
                }
            }
            Change::Rotate | Change::Remove { .. } => fresh(group, &version)?,
            Change::LegacyOff => Epoch {
                eid: Some(parent.epoch_id()),
                commit: parent.version().epoch.commit,
                boxes: vec![],
            },
            _ => return Err(INVALID.into()),
        };
        version.sig = self.0.device.sign(&version.signature_input(&group));
        let fetch = verify_fetch(
            chain,
            &[ServedVersion {
                record: &version.encode(),
                at,
            }],
        );
        if fetch.applied != 1 || fetch.stopped.is_some() {
            return Err(INVALID.into());
        }
        Ok(fetch.chain)
    }

    pub fn enroll(
        &self,
        participant: Participant,
        via: JoinVia,
        transcript: Hash,
        hlc: Hlc,
        at: ServedAt,
    ) -> Result<Chain, String> {
        if transcript == Hash::EMPTY {
            return Err(INVALID.into());
        }
        let parent = self.0.chain.head().version();
        let mut members = parent.members.clone();
        let new = participant.member(
            via.via(),
            Some(self.0.device.device()),
            parent.v.checked_add(1).ok_or(INVALID)?,
        )?;
        if members
            .iter()
            .any(|m| m.sign == new.sign || m.boxk == new.boxk)
            || new.sign == parent.recovery.sign
            || new.boxk == parent.recovery.boxk
        {
            return Err(INVALID.into());
        }
        let change = Change::Add {
            device: new.device.clone(),
            via,
            transcript,
            adopts: vec![],
        };
        members.push(new);
        self.advance(change, members, hlc, at)
    }

    pub fn rotate(&self, hlc: Hlc, at: ServedAt) -> Result<Chain, String> {
        self.advance(
            Change::Rotate,
            self.0.chain.head().version().members.clone(),
            hlc,
            at,
        )
    }

    /// A removal includes the exact frozen heads for the target and all of
    /// its descendants. The verifier independently computes that set.
    pub fn remove(
        &self,
        device: DeviceId,
        mut freeze: Vec<Freeze>,
        hlc: Hlc,
        at: ServedAt,
    ) -> Result<Chain, String> {
        freeze.sort_by(|a, b| a.device.cmp(&b.device));
        let cascade = freeze
            .iter()
            .filter(|f| f.device != device)
            .map(|f| f.device.clone())
            .collect();
        let mut members = self.0.chain.head().version().members.clone();
        for m in &mut members {
            if freeze.iter().any(|f| f.device == m.device) {
                m.status = Status::Removed;
            }
        }
        self.advance(
            Change::Remove {
                device,
                cascade,
                keep: vec![],
                freeze,
            },
            members,
            hlc,
            at,
        )
    }

    // spec[impl sync.sealed.companion-cutover]
    pub fn end_legacy(
        &self,
        ads: &[Advertisement],
        hlc: Hlc,
        at: ServedAt,
    ) -> Result<Chain, String> {
        if self.0.legacy_ended() || !self.0.all_support_sealing(ads) {
            return Err(INVALID.into());
        }
        self.advance(
            Change::LegacyOff,
            self.0.chain.head().version().members.clone(),
            hlc,
            at,
        )
    }

    /// A newly enrolled writer needs the same authenticated grants as a
    /// reader to verify journal pages from before enrollment.
    pub fn install_history(&mut self, grant: &HistoryGrant) -> Result<(), String> {
        self.0.install_history(grant)
    }

    /// Wrap one earlier epoch only for a current member approved at this head.
    pub fn grant_history(&self, recipient: &DeviceId, epoch: Hash) -> Result<HistoryGrant, String> {
        let head = self.0.chain.head();
        if !head
            .active()
            .any(|m| m.device == self.0.device.device() && m.caps.contains(&Cap::Approves))
            || head.epoch_id() == epoch
        {
            return Err(INVALID.into());
        }
        let member = head
            .active()
            .find(|m| m.device == *recipient && replica(m))
            .ok_or(INVALID)?;
        let mut grant = HistoryGrant {
            group_id: self.group_id(),
            head: self.head(),
            key_epoch: hex(epoch),
            recipient: recipient.as_str().into(),
            issuer: self.author(),
            wrapped: String::new(),
            sig: String::new(),
        };
        let key = self.0.secrets.get(&epoch).ok_or(INVALID)?;
        grant.wrapped = B64.encode(crypto::wrap(&member.boxk, &grant.context(), key)?.0);
        grant.sig = B64.encode(self.0.device.sign(&grant.input()).0);
        Ok(grant)
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryGrant {
    pub group_id: String,
    pub head: String,
    pub key_epoch: String,
    pub recipient: String,
    pub issuer: String,
    pub wrapped: String,
    pub sig: String,
}

impl HistoryGrant {
    fn context(&self) -> Vec<u8> {
        bytes((
            "vapor.history.box.v1",
            &self.group_id,
            &self.head,
            &self.key_epoch,
            &self.recipient,
            &self.issuer,
        ))
    }
    fn input(&self) -> Vec<u8> {
        bytes((
            "vapor.history.grant.v1",
            hex(Hash::of(&self.context())),
            &self.wrapped,
        ))
    }
}

impl Reader<'_> {
    pub fn install_history(&mut self, grant: &HistoryGrant) -> Result<(), String> {
        if grant.group_id != self.group_id()
            || grant.recipient != self.author()
            || grant.sig.len() != 86
            || grant.wrapped.len() > 2800
        {
            return Err(INVALID.into());
        }
        let version = self.version(&grant.head).ok_or(INVALID)?;
        let issuer = version
            .active()
            .find(|m| m.device.as_str() == grant.issuer && m.caps.contains(&Cap::Approves))
            .ok_or(INVALID)?;
        if !version
            .active()
            .any(|m| m.device.as_str() == grant.recipient && replica(m))
        {
            return Err(INVALID.into());
        }
        let previous = self
            .chain
            .versions()
            .iter()
            .find(|v| {
                v.version().v < version.version().v
                    && hex(v.epoch_id()) == grant.key_epoch
                    && v.epoch_id() != version.epoch_id()
            })
            .ok_or(INVALID)?;
        let sig = B64.decode(&grant.sig).map_err(|_| INVALID)?;
        UnparsedPublicKey::new(&ED25519, issuer.sign.0)
            .verify(&grant.input(), &sig)
            .map_err(|_| INVALID)?;
        let boxed = SealedBox(B64.decode(&grant.wrapped).map_err(|_| INVALID)?);
        let key = self
            .device
            .unbox(&grant.context(), &boxed, previous.version().epoch.commit)?;
        self.secrets.insert(previous.epoch_id(), key);
        Ok(())
    }
}
