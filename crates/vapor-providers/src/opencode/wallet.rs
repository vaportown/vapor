// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Durable host allowance. The short file lock serializes read/modify/write.
//! A separate nonblocking lock covers the entire paid call, including recovery.
//! A crash drops the latter but leaves the persisted hold intact.

use super::{
    allowance::{Ledger, Usd},
    routing::valid_model,
    usage::valid_generation,
};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use vapor_os::private_file::{self, Create};
use vapor_proto::home::{DefaultEdit, PaidFallback, SUGGESTED_WEEKLY_USD};

#[derive(Debug)]
pub struct FileLock(std::fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // A child between fork and exec can keep the file description open.
        // Release the lock as soon as our operation ends.
        let _ = self.0.unlock();
    }
}

const UNAVAILABLE: &str =
    "The private OpenRouter allowance is unreadable. Restore its file before spending.";
pub const BUSY: &str =
    "OpenRouter sign-in, checkout, or request in progress. Wait for it to finish.";

pub fn now() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "Check the system clock.")
}

#[derive(Clone)]
pub struct Wallet(pub PathBuf);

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

impl Ledger {
    /// [limit.other-client] The review binds the sign-in, choice, and cap. A
    /// receipt arriving during review doesn't invalidate those settings.
    pub fn settings(&self) -> Option<PaidFallback> {
        use sha2::{Digest, Sha256};
        let enabled = self.fallback_enabled();
        let weekly = self.limit.map(Usd::compact);
        let revision = Sha256::digest(
            serde_json::to_vec(&(
                self.connection.as_ref()?,
                self.limit,
                enabled,
                super::allowance::Consent::current(),
            ))
            .ok()?,
        )
        .into();
        Some(PaidFallback {
            enabled,
            weekly,
            revision,
        })
    }
}

impl Wallet {
    pub fn inspect(root: &Path) -> Result<Self, &'static str> {
        match std::fs::symlink_metadata(root) {
            Ok(m) if m.is_dir() && private_file::is_private(&m) == Some(true) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err("The OpenCode profile must be a private folder."),
        }
        Ok(Self(root.to_owned()))
    }

    pub fn for_home(home: &Path) -> Result<Self, &'static str> {
        Self::inspect(&home.join(".local/share/vapor-opencode"))
    }

    pub fn change(&self, edit: &DefaultEdit) -> Result<(), &'static str> {
        const CHANGED: &str = "OpenRouter settings changed. Review the weekly limit again.";
        let seen = match edit {
            DefaultEdit::PaidFallback { seen, .. } | DefaultEdit::WeeklyAllowance { seen, .. } => {
                seen
            }
            _ => return Err(CHANGED),
        };
        // A request may already have reserved its charge. Revoking permission
        // takes only the ledger lock, so a retry cannot beat the opt-out.
        let _exclusive = if matches!(edit, DefaultEdit::PaidFallback { enabled: false, .. }) {
            None
        } else {
            Some(self.exclusive()?)
        };
        self.update(|ledger| {
            if ledger.settings().as_ref() != Some(seen) {
                return Err(CHANGED);
            }
            match edit {
                DefaultEdit::PaidFallback { enabled, .. } => {
                    if *enabled && ledger.limit.is_none() {
                        ledger.set_limit(Usd::budget(SUGGESTED_WEEKLY_USD));
                    }
                    ledger.set_fallback(*enabled)
                }
                DefaultEdit::WeeklyAllowance { amount, .. } => {
                    let cap = Usd::budget(amount)
                        .ok_or("Enter a positive USD amount with up to two decimal places.")?;
                    ledger.set_limit(Some(cap));
                    Ok(())
                }
                _ => Err(CHANGED),
            }
        })
    }
    /// Inspect an active sign-in, checkout, or request without creating a lock file.
    pub fn busy(&self) -> Result<bool, &'static str> {
        let lock = match private_file::open_regular(&self.0.join("request.lock")) {
            Ok(file) if private_file::owned_private_regular(&file).unwrap_or(false) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            _ => return Err(UNAVAILABLE),
        };
        probe(lock)
    }

    pub fn exclusive(&self) -> Result<FileLock, &'static str> {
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
    pub fn snapshot(&self) -> Result<Ledger, &'static str> {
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

    pub fn read(&self) -> Result<Ledger, &'static str> {
        self.update(|ledger| Ok(ledger.clone()))
    }

    pub fn update<T>(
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
    use crate::opencode::allowance::PENDING;
    use std::fs::File;

    #[test]
    fn approval_cannot_cross_a_sign_in_or_change_an_amount_in_the_background() {
        let root = tempfile::tempdir().unwrap();
        let wallet = Wallet(root.path().into());
        assert_eq!(wallet.snapshot().unwrap().settings(), None);
        let enable = |seen| DefaultEdit::PaidFallback {
            seen,
            enabled: true,
        };
        let read = || wallet.snapshot().unwrap().settings().unwrap();
        wallet
            .update(|l| {
                l.connection = Some("ac".repeat(16));
                Ok(())
            })
            .unwrap();
        let off = read();
        assert!(!off.enabled);
        assert!(off.weekly.is_none());
        wallet.change(&enable(off.clone())).unwrap();
        assert!(read().enabled);
        assert_eq!(read().weekly.as_deref(), Some("$10.00"));
        assert!(wallet.change(&enable(off)).is_err());
        wallet
            .change(&DefaultEdit::WeeklyAllowance {
                seen: read(),
                amount: "3.25".into(),
            })
            .unwrap();
        assert_eq!(read().weekly.as_deref(), Some("$3.25"));
        let current = read();
        for bad in ["off", "0", "-1", "1.001", "10000000000000", "1e2"] {
            assert!(
                wallet
                    .change(&DefaultEdit::WeeklyAllowance {
                        seen: current.clone(),
                        amount: bad.into()
                    })
                    .is_err()
            );
            assert_eq!(read(), current);
        }
        let active = wallet.exclusive().unwrap();
        wallet
            .change(&DefaultEdit::PaidFallback {
                seen: current,
                enabled: false,
            })
            .unwrap();
        drop(active);
        let before = read();
        assert!(!before.enabled);
        assert_eq!(before.weekly.as_deref(), Some("$3.25"));
        wallet
            .update(|l| {
                l.connection = Some("ba".repeat(16));
                Ok(())
            })
            .unwrap();
        assert!(wallet.change(&enable(before)).is_err());
        assert!(!read().enabled);
        let _pending = wallet.exclusive().unwrap();
        assert_eq!(wallet.change(&enable(read())), Err(BUSY));
    }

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
