// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Stubs for the removed definition store. The tables stay; nothing writes them.

use super::VaporStore;

pub const GLOBAL_OWNER: &str = "global";

impl VaporStore {
    pub fn definition_body_at(&self, _owner: &str, _hash: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
}
