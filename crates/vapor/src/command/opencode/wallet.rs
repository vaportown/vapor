// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Durable host allowance. The short file lock serializes read/modify/write.
//! A separate nonblocking lock covers the entire paid call, including recovery.
//! A crash drops the latter but leaves the persisted hold intact.

use crate::command::FileLock;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use vapor_os::private_file::{self, Create};
use vapor_providers::opencode::{allowance::Ledger, routing::valid_model, usage::valid_generation};

const UNAVAILABLE: &str =
    "The private OpenRouter allowance is unreadable. Restore its file before spending.";
pub(super) const BUSY: &str =
    "OpenRouter sign-in, checkout, or request in progress. Wait for it to finish.";

pub(super) fn now() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "Check the system clock.")
}

#[derive(Clone)]
pub(super) struct Wallet(pub(super) PathBuf);

/// Whether someone else holds `file` for writing.
fn probe(file: std::fs::File) -> Result<bool, &'static str> {
    match file.try_lock_shared() {
        // Unlock rather than only close: a child between fork and exec shares the
        // open file, and the probe's lock would turn the next request away.
        Ok(()) => {
            drop(FileLock(file));
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(_) => Err(UNAVAILABLE),
    }
}

impl Wallet {
    /// Inspect an active sign-in, checkout, or request without creating a lock file.
    pub(super) fn busy(&self) -> Result<bool, &'static str> {
        let lock = match private_file::open_regular(&self.0.join("request.lock")) {
            Ok(file) if private_file::owned_private_regular(&file).unwrap_or(false) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            _ => return Err(UNAVAILABLE),
        };
        probe(lock)
    }

    pub(super) fn exclusive(&self) -> Result<FileLock, &'static str> {
        let file = private_file::open(&self.0.join("request.lock"), Create::OpenOrCreate)
            .map_err(|_| UNAVAILABLE)?;
        if !private_file::owned_private_regular(&file).unwrap_or(false) {
            return Err(UNAVAILABLE);
        }
        file.try_lock().map_err(|_| BUSY)?;
        Ok(FileLock(file))
    }

    /// Writers publish complete files by rename. A setup probe must not
    /// create a lock, roll the week forward, or touch the password store.
    pub(super) fn snapshot(&self) -> Result<Ledger, &'static str> {
        let mut state = self.read_file()?;
        state.advance(now()?)?;
        Ok(state)
    }

    fn read_file(&self) -> Result<Ledger, &'static str> {
        let path = self.0.join("allowance.json");
        let state: Ledger = match private_file::open_regular(&path) {
            Ok(file) if private_file::owned_private_regular(&file).unwrap_or(false) => {
                let mut bytes = Vec::new();
                file.take(8193)
                    .read_to_end(&mut bytes)
                    .map_err(|_| UNAVAILABLE)?;
                if bytes.len() > 8192 {
                    return Err(UNAVAILABLE);
                }
                serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ledger::default(),
            _ => return Err(UNAVAILABLE),
        };
        check(&state)?;
        Ok(state)
    }

    pub(super) fn read(&self) -> Result<Ledger, &'static str> {
        self.update(|ledger| Ok(ledger.clone()))
    }

    pub(super) fn update<T>(
        &self,
        change: impl FnOnce(&mut Ledger) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let lock = private_file::lock(&self.0.join("allowance.lock")).map_err(|_| UNAVAILABLE)?;
        let lock = FileLock(lock);
        if !private_file::owned_private_regular(&lock.0).unwrap_or(false) {
            return Err(UNAVAILABLE);
        }
        let path = self.0.join("allowance.json");
        let mut state = self.read_file()?;
        let before = state.clone();
        state.advance(now()?)?;
        let result = change(&mut state)?;
        if before != state {
            check(&state)?;
            let mut stage = tempfile::NamedTempFile::new_in(&self.0).map_err(|_| UNAVAILABLE)?;
            stage
                .write_all(&serde_json::to_vec(&state).map_err(|_| UNAVAILABLE)?)
                .map_err(|_| UNAVAILABLE)?;
            stage.as_file().sync_all().map_err(|_| UNAVAILABLE)?;
            stage.persist(&path).map_err(|_| UNAVAILABLE)?;
            private_file::sync_dir(&self.0).map_err(|_| UNAVAILABLE)?;
        }
        Ok(result)
    }
}

fn check(state: &Ledger) -> Result<(), &'static str> {
    let valid = |model: &str, generation: Option<&str>| {
        valid_model(model) && generation.is_none_or(valid_generation)
    };
    if state
        .connection
        .as_ref()
        .is_some_and(|id| id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        || state.pending.as_ref().is_some_and(|h| {
            !valid(&h.model, h.generation.as_deref())
                || h.canonical.as_deref().is_some_and(|s| !valid_model(s))
        })
        || state
            .last
            .as_ref()
            .is_some_and(|r| !valid(&r.model, r.generation.as_deref()))
    {
        return Err(UNAVAILABLE);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use vapor_providers::opencode::allowance::{PENDING, Usd};

    #[test]
    fn inherited_descriptor_does_not_extend_a_finished_request() {
        let root = tempfile::tempdir().unwrap();
        let w = Wallet(root.path().into());
        let active = w.exclusive().unwrap();
        // A concurrent fork shares the open file description until exec.
        let inherited = active.0.try_clone().unwrap();
        assert_eq!(w.exclusive().unwrap_err(), BUSY);
        drop(active);
        let _next = w.exclusive().unwrap();
        drop(inherited);
        assert_eq!(w.exclusive().unwrap_err(), BUSY);
    }

    #[test]
    fn crash_releases_lock_but_only_a_receipt_closes_the_hold() {
        let root = tempfile::tempdir().unwrap();
        let w = Wallet(root.path().into());
        let id = "01".repeat(16);
        let amount = Usd::budget("1").unwrap();
        let active = w.exclusive().unwrap();
        let n = w
            .update(|l| {
                l.connection = Some(id.clone());
                l.limit = Some(amount);
                l.reserve(&id, "m/a", amount, amount, Usd::ZERO, now()?)
            })
            .unwrap();
        let other = Wallet(root.path().into());
        assert_eq!(other.exclusive().unwrap_err(), BUSY);
        assert_eq!(other.read().unwrap().pending.unwrap().number, n);
        drop(active);
        let _recover = other.exclusive().unwrap();
        assert_eq!(
            other.update(|l| l.reserve(&id, "m/b", amount, amount, Usd::ZERO, now()?)),
            Err(PENDING)
        );
        other.update(|l| l.settle(n, amount, true)).unwrap();
        assert_eq!(w.read().unwrap().remaining(Usd::ZERO), Some(Usd::ZERO));
        assert!(w.update(|l| l.settle(n, amount, false)).is_err());
        let path = root.path().join("allowance.json");
        assert!(private_file::owned_private_regular(&File::open(&path).unwrap()).unwrap());
        std::fs::write(path, b"{").unwrap();
        assert_eq!(w.read(), Err(UNAVAILABLE));
    }

    #[test]
    fn a_busy_probe_releases_its_lock_while_a_child_still_shares_the_file() {
        let root = tempfile::tempdir().unwrap();
        let wallet = Wallet(root.path().to_owned());
        drop(wallet.exclusive().unwrap());
        let file = private_file::open_regular(&root.path().join("request.lock")).unwrap();
        // What fork leaves in a child until it execs.
        let inherited = file.try_clone().unwrap();
        assert!(!probe(file).unwrap());
        assert!(wallet.exclusive().is_ok());
        drop(inherited);
    }
}
