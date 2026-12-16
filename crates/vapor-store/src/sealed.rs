// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Opt-in personal companion for verified device groups. The v1 queue, clocks,
//! cursor, and session filtering remain independent. A record carries one
//! independently mergeable field. Multi-value decisions use a single field.

mod crypto;
mod enrollment;
#[cfg(any(test, feature = "test-template"))]
pub mod fixture;
mod group;
mod journal;
mod pairing;
mod wire;

#[cfg(test)]
mod tests;

pub use crypto::DeviceKeys;
pub use enrollment::{HistoryGrant, Participant};
pub use group::{Reader, Writer};
pub use journal::SealedProgress;
pub use pairing::{PairedGroup, Pairing};
pub use wire::{Advertisement, Field, Item, new_key};

use vapor_device::Hash;

fn hex(hash: Hash) -> String {
    use std::fmt::Write;
    hash.0.iter().fold(String::with_capacity(64), |mut s, b| {
        write!(s, "{b:02x}").expect("write to string");
        s
    })
}

fn digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn bytes(value: impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(&value).expect("fixed tuple of strings and unsigned integers")
}
