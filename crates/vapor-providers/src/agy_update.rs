// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! When Vapor last updated Antigravity's client, and whether that worked. The daemon writes it
//! down, and `vapor doctor` reads it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use vapor_proto::home::Secs;

/// The copy that Antigravity's own installer made. Whatever installed another copy also
/// updates it.
pub fn program(home: &Path) -> Option<PathBuf> {
    let program = home.join(".local/bin/agy");
    let ours = program.symlink_metadata().is_ok_and(|m| m.is_file());
    ours.then_some(program)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub began: Secs,
    /// Nothing while it runs, and when the daemon ended before it did.
    pub worked: Option<bool>,
}

impl Update {
    pub fn file(home: &Path) -> PathBuf {
        home.join(".cache/vapor/agy-update.json")
    }

    /// The last one. A missing or damaged file is none.
    pub fn last(home: &Path) -> Option<Self> {
        let bytes = std::fs::read(Self::file(home)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}
