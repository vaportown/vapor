// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A temporary database folder for tests.

use super::mint_id;
use std::path::PathBuf;

pub(crate) struct Fixture(PathBuf);
impl Fixture {
    pub(crate) fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("vapor-mission-shadow-{}", mint_id(1).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    pub(crate) fn path(&self) -> PathBuf {
        self.0.join("vapor.db")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
