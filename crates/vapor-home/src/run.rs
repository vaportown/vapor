// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The loop: keys, taps, and daemon events in, frames out.

use crate::link::Link;
use std::io;
use std::path::PathBuf;

/// How the screen ended. The terminal is as it was before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Quit,
    /// Vapor was updated. Start the same command again.
    Restart,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The file that keeps the last screen and the unsent prompt. Without one, nothing is kept.
    pub saved: Option<PathBuf>,
    /// The Rex block that shows this screen.
    pub block: Option<String>,
}

impl Options {
    pub fn from_env() -> Self {
        Self {
            saved: None,
            block: std::env::var("REX_BLOCK").ok().filter(|b| !b.is_empty()),
        }
    }
}

/// Shows the screen until the person quits. It blocks, and it needs no async runtime.
pub fn run(_link: Box<dyn Link>, _options: Options) -> io::Result<Exit> {
    Err(io::ErrorKind::Unsupported.into())
}
