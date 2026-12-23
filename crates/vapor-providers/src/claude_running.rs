// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a Claude conversation runs with.
//!
//! A stand-in that reads the model alone, until the reader that also knows effort and
//! ultracode lands under these names.

use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Running {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub ultracode: bool,
}

/// The settings of the newest turn that the record at `path` names.
pub fn running(path: &Path) -> Option<Running> {
    let model = crate::codex_running::newest(path, |row| {
        let model = row["message"]["model"].as_str()?;
        (row["type"] == "assistant" && !model.starts_with('<')).then(|| model.to_owned())
    })?;
    Some(Running {
        model: Some(model),
        ..Running::default()
    })
}
