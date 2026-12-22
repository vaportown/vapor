// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor host health` is gone. These names stay until `command.rs` drops them.

pub(crate) const USAGE: &str = "Vapor no longer reports host health";

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Recording;

impl Recording {
    pub(crate) fn parse(_args: impl Iterator<Item = String>) -> Result<Self, String> {
        Err(USAGE.into())
    }

    pub(crate) fn run(&self) -> Result<i32, String> {
        Err(USAGE.into())
    }
}

pub(crate) fn run() -> Result<i32, String> {
    Err(USAGE.into())
}
