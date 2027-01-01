// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! When Vapor last updated a client, and whether that worked. The daemon writes it down, and
//! `vapor doctor` reads it.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use vapor_proto::ProviderKind;
use vapor_proto::home::Secs;

/// The clients that the daemon updates, with their commands. Claude Code updates itself.
pub const CLIENTS: [(ProviderKind, &str); 2] = [
    (ProviderKind::Antigravity, "agy"),
    (ProviderKind::Codex, "codex"),
];

/// The copy of a client that its own installer made. Whatever installed another copy also
/// updates it.
pub fn program(client: ProviderKind, home: &Path) -> Option<PathBuf> {
    match client {
        ProviderKind::Claude | ProviderKind::Grok => None,
        ProviderKind::Antigravity => {
            let program = home.join(".local/bin/agy");
            let ours = program.symlink_metadata().is_ok_and(|m| m.is_file());
            ours.then_some(program)
        }
        // Each release has its own folder, and one link says which is in use. So a session that
        // starts during an update gets a whole program. A package manager replaces it in place.
        ProviderKind::Codex => {
            let program = home.join(".local/bin/codex");
            let own = home.join(".codex/packages/standalone");
            // Missing when the person chose a release, which then stays.
            let newest = std::fs::read_to_string(own.join("auto-update-version")).ok()?;
            let newest = own.join("releases").join(newest).join("bin/codex");
            let ours = program.canonicalize().ok()? == newest.canonicalize().ok()?;
            ours.then_some(program)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub began: Secs,
    /// Nothing while it runs, and when the daemon ended before it did.
    pub worked: Option<bool>,
}

impl Update {
    pub fn file(client: ProviderKind, home: &Path) -> PathBuf {
        home.join(format!(".cache/vapor/{}-update.json", client.as_str()))
    }

    /// The last one. A missing or damaged file is none.
    pub fn last(client: ProviderKind, home: &Path) -> Option<Self> {
        let bytes = std::fs::read(Self::file(client, home)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}
