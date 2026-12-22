// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The trigger definitions are gone. These names stay until the shared-file owner
//! removes this crate and the calls to it.

pub mod definition;

pub const TRIGGERS_FEATURE: &str = "triggers";

pub struct Definition;

impl Definition {
    pub fn parse(_: &serde_json::Value) -> Result<Self, String> {
        Ok(Self)
    }
}

pub struct Armed {
    pub id: String,
    pub definition: Definition,
    pub enabled: bool,
    pub since: u64,
    pub revision: u64,
}

pub enum Outcome {
    NoMatch(()),
}

pub fn decide<E>(_: &Armed, _: &E, _: &[String], _: u32) -> Outcome {
    Outcome::NoMatch(())
}
