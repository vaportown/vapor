// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Install a device group's history before opening a writer. A signed
//! removal must invalidate cached handles even on the device that lost
//! access and cannot obtain the new epoch key.

use super::{Advertisement, DeviceKeys, Writer, crypto::INVALID, hex};
use crate::VaporStore;
use vapor_device::{Chain, DeviceId, sealed_profile};

/// From the authenticated pairing and the current account on this device.
/// Never take these expectations from the untrusted history response.
#[derive(Clone, Copy)]
pub struct Pairing<'a> {
    pub origin: &'a str,
    pub account: &'a str,
    pub group_id: &'a str,
    pub head: &'a str,
    pub device: &'a DeviceId,
}

/// A paired store invalidates open handles on suspension. The generation
/// survives a second successful sign-in, even to the same account and group.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Access {
    Local,
    Paired(i64),
    Suspended,
}

pub struct PairedGroup {
    chain: Chain,
    access: Access,
    device: DeviceId,
}

impl VaporStore {
    /// The prior head is a compare-and-swap guard. Supply None only when
    /// enrolling a fresh store. To reopen, pass the last accepted head.
    /// The pin, legacy cutoff, and all frozen histories commit together.
    // spec[impl sync.sealed.companion-cutover]
    pub fn install_sealed_group(
        &self,
        pairing: Pairing<'_>,
        previous: Option<&str>,
        packets: &[&[u8]],
    ) -> Result<PairedGroup, String> {
        let chain = sealed_profile::sealed_chain(packets).ok_or(INVALID)?;
        if pairing.origin.is_empty()
            || pairing.account.is_empty()
            || pairing.group_id != hex(chain.group_id())
            || pairing.head != hex(chain.head().hash())
            || !chain
                .versions()
                .iter()
                .any(|v| v.active().any(|member| &member.device == pairing.device))
        {
            return Err(INVALID.into());
        }
        let access = self.pin_group(&chain, previous, Some(pairing))?;
        Ok(PairedGroup {
            chain,
            access,
            device: pairing.device.clone(),
        })
    }
}

impl PairedGroup {
    /// The platform retains the device keys. An epoch key alone cannot
    /// authorize a removed device or substitute a second member's identity.
    pub fn writer<'a>(
        &'a self,
        keys: &'a DeviceKeys,
        current: &[Advertisement],
    ) -> Result<Writer<'a>, String> {
        if self.access == Access::Suspended
            || self.device != keys.device()
            || !sealed_profile::supports_all(self.chain.head(), current)
        {
            return Err(INVALID.into());
        }
        let mut writer = Writer::new(&self.chain, keys)?;
        writer.0.access = self.access;
        Ok(writer)
    }
}

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;
