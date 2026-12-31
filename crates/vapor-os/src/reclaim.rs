// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Inspect a cache or a linked checkout chosen by Shepherd. The daemon checks the project, Git,
//! and active work. This module confines changes to the entries it inspected.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod handles;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use native::{Candidate, inspect, inspect_registration, inspect_worktree};

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod unsupported {
    use std::path::Path;
    use std::time::SystemTime;

    pub enum Candidate {}

    pub fn inspect(
        _: &Path,
        _: &Path,
        _: (u64, u64),
        _: SystemTime,
    ) -> Result<Candidate, &'static str> {
        Err("Shepherd can reclaim caches on macOS and Linux only.")
    }

    pub fn inspect_registration(_: &Path) -> Result<Candidate, &'static str> {
        Err("Shepherd can reclaim worktrees on macOS and Linux only.")
    }

    pub fn inspect_worktree(
        _: &Path,
        _: (u64, u64),
        _: &[&str],
    ) -> Result<Candidate, &'static str> {
        Err("Shepherd can reclaim worktrees on macOS and Linux only.")
    }

    impl Candidate {
        pub fn verify(&self) -> Result<(), &'static str> {
            match *self {}
        }

        pub fn unchanged_by(&self, _: &std::ffi::CStr, _: u64) -> bool {
            match *self {}
        }

        pub fn latest_secs(&self) -> u64 {
            match *self {}
        }

        pub fn bytes(&self) -> u64 {
            match *self {}
        }

        pub fn fingerprint(&self) -> String {
            match *self {}
        }

        pub fn apply(
            self,
            _: impl FnMut() -> Result<(), &'static str>,
        ) -> Result<(), &'static str> {
            match self {}
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use unsupported::{Candidate, inspect, inspect_registration, inspect_worktree};
