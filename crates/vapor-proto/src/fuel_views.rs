// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Display-only Fuel totals at the owning host. All times are UTC Unix seconds.
use crate::session_views::{MAX_MEMBERS, SessionViewTarget, opaque_id};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_BUCKETS: usize = 64;
pub const READ_FEATURE: &str = "fuel-window-read-v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelWindow {
    pub start_secs: u64,
    pub bucket_secs: u32,
    pub buckets: u8,
}

impl FuelWindow {
    /// End is exclusive. Every timestamp must also be exact on JavaScript clients.
    pub fn end_secs(self) -> Option<u64> {
        let width = u64::from(self.bucket_secs);
        let end = self
            .start_secs
            .checked_add(width * u64::from(self.buckets))?;
        (width != 0 && (1..=MAX_BUCKETS).contains(&usize::from(self.buckets)) && end < (1u64 << 53))
            .then_some(end)
    }
}

/// The local person reviews an exact set of current Sessions rows and one fixed window.
/// A subsequent member admitted to Sessions cannot join this selection automatically.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewFuelWindow {
    pub host_id: String,
    pub sessions_grant_id: String,
    pub rows: Vec<SessionViewTarget>,
    pub window: FuelWindow,
}

impl ReviewFuelWindow {
    pub fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
            && opaque_id(&self.sessions_grant_id, "g-")
            && self.window.end_secs().is_some()
            && (1..=MAX_MEMBERS).contains(&self.rows.len())
            && self.rows.iter().all(|r| {
                opaque_id(&r.id, "r-") && opaque_id(&r.revision, "v-") && ids.insert(&r.id)
            })
    }
}

/// A live aggregate. Only fixed-bin totals and their review-scoped identities leave the host.
/// Use decimal strings for sums: 256 valid SQLite integers can exceed both i64 and JS Number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelMark {
    pub id: String,
    pub revision: String,
    pub start_secs: u64,
    pub measured_microfuel: String,
    pub measured_passes: u16,
    pub unpriced_passes: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelSeries {
    pub window: FuelWindow,
    pub marks: Vec<FuelMark>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedFuelWindow {
    pub grant_id: String,
    pub receipt: String,
    pub series: FuelSeries,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelViewProfile {
    pub version: u8,
    pub host_id: String,
    pub grant_id: String,
    pub credential: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmitFuelWindow {
    pub host_id: String,
    pub sessions_grant_id: String,
    pub grant_id: String,
    pub receipt: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FuelQuery {
    #[serde(rename = "fuel.window")]
    Window,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadFuelWindow {
    pub query: FuelQuery,
    pub host_id: String,
    pub grant_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeFuelWindow {
    pub host_id: String,
    pub grant_id: String,
}

pub fn fuel_credential(value: &str) -> bool {
    value.strip_prefix("vapor-fuel-").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

impl FuelViewProfile {
    pub fn valid(&self) -> bool {
        self.version == 1
            && !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
            && opaque_id(&self.grant_id, "f-")
            && fuel_credential(&self.credential)
    }
}

impl FuelSeries {
    pub fn valid(&self) -> bool {
        if self.window.end_secs().is_none() || self.marks.len() != usize::from(self.window.buckets)
        {
            return false;
        }
        let mut ids = HashSet::new();
        let mut passes = 0usize;
        self.marks.iter().enumerate().all(|(i, m)| {
            passes += usize::from(m.measured_passes) + usize::from(m.unpriced_passes);
            let Some(amount) = m.measured_microfuel.parse::<u128>().ok() else {
                return false;
            };
            opaque_id(&m.id, "m-")
                && opaque_id(&m.revision, "v-")
                && ids.insert(&m.id)
                && passes <= MAX_MEMBERS
                && m.start_secs
                    == self.window.start_secs + i as u64 * u64::from(self.window.bucket_secs)
                && m.measured_microfuel == amount.to_string()
                && amount <= u128::from(m.measured_passes) * (i64::MAX as u128)
        })
    }
}

/// Reference to one reviewed bin. It carries no charge, credential or right to disclose it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelMarkReference {
    pub host_id: String,
    pub project: String,
    pub grant_id: String,
    pub mark_id: String,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFuelMark {
    pub mark: FuelMark,
    pub end_secs: u64,
}

pub const PAIRED_FUEL_AUDIENCE: &str = "vapor.fuel.paired.v1";
pub const PAIRED_FUEL_READ_FEATURE: &str = "fuel-window-paired-read-v1";

/// The local person names the destination of a separately reviewed financial grant.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuelRecipient<T> {
    pub device_id: String,
    pub review: T,
}

/// Public coordinates of one admitted financial display. The device signs in separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedFuelLocator {
    pub version: u8,
    pub issuer: String,
    pub audience: String,
    pub host_id: String,
    pub grant_id: String,
}

impl PairedFuelLocator {
    pub fn valid(&self) -> bool {
        self.version == 1
            && self.issuer == crate::session_views::PAIRED_ISSUER
            && self.audience == PAIRED_FUEL_AUDIENCE
            && !self.host_id.is_empty()
            && self.host_id.len() <= 256
            && !self.host_id.chars().any(char::is_control)
            && opaque_id(&self.grant_id, "f-")
    }
}
