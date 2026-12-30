// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Inspect one cache chosen by Shepherd. The daemon checks the project, Git,
//! and active work. This module confines changes to the entries it inspected.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod handles;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use native::{Candidate, inspect};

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

    impl Candidate {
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
pub use unsupported::{Candidate, inspect};
