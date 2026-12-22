// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Saved links are gone. What a person saved stays in the `reading_*` tables.
//! These names remain until their callers go.
use super::VaporStore;
use vapor_library::capture::Selection;

#[derive(Clone, PartialEq, Eq)]
pub struct Scope {
    pub host: String,
    pub kind: String,
    pub id: String,
}

impl VaporStore {
    /// Saving is off, whatever the stored choice says.
    pub fn reading_enabled(&self, _host: &str) -> Result<Option<u64>, String> {
        Ok(None)
    }

    pub fn reading_capture(
        &self,
        _scope: &Scope,
        _selection: &Selection,
        _epoch: u64,
        _now: u64,
    ) -> Result<(), String> {
        Ok(())
    }
}
