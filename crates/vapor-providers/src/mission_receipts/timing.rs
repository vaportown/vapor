// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Best-effort observations of a mission worker's opening. Only the daemon
//! prepares a trace. Each file holds the first observed Unix millisecond for
//! that stage. These files never take part in the launch or claim decision.
//!
//! A pane notice can arrive without an open reply. A gap between the pane
//! notice and wrapper entry can include login shell and executable startup.
//! A missing timestamp leaves that stage unknown.

use super::{Create, private_file, starts};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy)]
pub enum Stage {
    Prepared,
    RexDispatched,
    RexUnsent,
    RexPane,
    RexReply,
    RexErrorReply,
    RexNoReply,
    WrapperEntered,
    Claimed,
    ClaimDenied,
    ClaimError,
    Registered,
    Fenced,
}

impl Stage {
    fn file_name(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::RexDispatched => "rex-dispatched",
            Self::RexUnsent => "rex-unsent",
            Self::RexPane => "rex-pane",
            Self::RexReply => "rex-reply",
            Self::RexErrorReply => "rex-error-reply",
            Self::RexNoReply => "rex-no-reply",
            Self::WrapperEntered => "wrapper-entered",
            Self::Claimed => "claimed",
            Self::ClaimDenied => "claim-denied",
            Self::ClaimError => "claim-error",
            Self::Registered => "registered",
            Self::Fenced => "fenced",
        }
    }
}

pub struct Trace<'a> {
    home: &'a Path,
    reference: String,
}

impl<'a> Trace<'a> {
    pub fn for_opening(home: &'a Path, opening: &str) -> Self {
        Self {
            home,
            reference: format!("{:x}", Sha256::digest(opening)),
        }
    }

    pub fn prepare(&self) {
        if self.home.is_absolute() && private_file::create_dir(&folder(self.home), true).is_ok() {
            self.write(Stage::Prepared, SystemTime::now());
        }
    }

    pub fn record(&self, stage: Stage) {
        self.record_at(stage, SystemTime::now());
    }

    pub fn record_at(&self, stage: Stage, at: SystemTime) {
        if self.home.is_absolute()
            && fs::symlink_metadata(self.path(Stage::Prepared)).is_ok_and(|m| m.is_file())
        {
            self.write(stage, at);
        }
    }

    fn write(&self, stage: Stage, at: SystemTime) {
        let Ok(at) = at.duration_since(SystemTime::UNIX_EPOCH) else {
            return;
        };
        if let Ok(mut file) = private_file::open(&self.path(stage), Create::New) {
            let _ = file.write_all(format!("{}\n", at.as_millis()).as_bytes());
        }
    }

    fn path(&self, stage: Stage) -> PathBuf {
        folder(self.home).join(format!("{}.{}", self.reference, stage.file_name()))
    }
}

/// This is the first boundary the wrapper can observe without changing the pane command.
pub fn wrapper_entered() {
    if let Ok(opening) = std::env::var(super::OPENING)
        && std::env::args_os()
            .nth(2)
            .is_some_and(|arg| arg == "--task")
        && let Some(home) = vapor_os::paths::local_client_home()
    {
        Trace::for_opening(&home, &opening).record(Stage::WrapperEntered);
    }
}

fn folder(home: &Path) -> PathBuf {
    starts(home).join(".timing")
}

fn valid_reference(reference: &str) -> bool {
    reference.len() == 64
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn sweep(home: &Path, age: Duration) {
    let directory = folder(home);
    if !fs::symlink_metadata(&directory).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|s| s.split_once('.'))
            .is_some_and(|(key, stage)| {
                valid_reference(key)
                    && !stage.is_empty()
                    && stage.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            })
            && private_file::owned_single_file(&entry.path())
                .ok()
                .flatten()
                .is_some_and(|m| {
                    m.modified()
                        .ok()
                        .and_then(|at| at.elapsed().ok())
                        .is_some_and(|elapsed| elapsed >= age)
                })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_receipts::{allow, fence, hold};

    // [missions.recover] Retiring an opening leaves its timing readable.
    // A delayed first pane cannot claim the receipt reserved for the retry.
    #[test]
    fn delayed_and_missing_wrapper_starts_stay_with_their_own_opening() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let first = Trace::for_opening(home, "worker");
        let retry = Trace::for_opening(home, "worker-retry");
        assert_ne!(first.reference, retry.reference);

        first.record(Stage::WrapperEntered);
        assert!(
            !first.path(Stage::WrapperEntered).exists(),
            "no daemon trace"
        );
        first.prepare();
        let at = |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
        first.record_at(Stage::RexDispatched, at(100));
        first.record_at(Stage::RexDispatched, at(200));
        assert_eq!(
            fs::read_to_string(first.path(Stage::RexDispatched)).unwrap(),
            "100\n"
        );
        first.record_at(Stage::RexPane, at(300));
        assert!(!first.path(Stage::WrapperEntered).exists());
        assert!(!first.path(Stage::Claimed).exists());

        assert!(fence(home, "worker"));
        first.record_at(Stage::Fenced, at(400));
        assert!(allow(home, "worker", "worker-retry").unwrap());
        retry.prepare();
        retry.record_at(Stage::RexDispatched, at(500));
        retry.record_at(Stage::RexNoReply, at(600));
        assert!(!retry.path(Stage::RexPane).exists());
        assert!(!retry.path(Stage::WrapperEntered).exists());

        first.record_at(Stage::WrapperEntered, at(700));
        assert!(hold(home, "worker", "worker", 100).unwrap().is_none());
        assert!(first.path(Stage::ClaimDenied).is_file());
        assert!(!first.path(Stage::Claimed).exists());

        retry.record_at(Stage::WrapperEntered, at(800));
        let claimed = hold(home, "worker", "worker-retry", 101).unwrap().unwrap();
        assert!(retry.path(Stage::Claimed).is_file());
        assert!(hold(home, "worker", "worker-retry", 102).unwrap().is_none());
        assert!(retry.path(Stage::ClaimDenied).is_file());
        claimed.unlock().unwrap();
        assert!(hold(home, "worker", "worker-retry", 103).unwrap().is_none());
    }

    #[test]
    fn a_failed_timing_write_leaves_the_claim_available() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let traced = Trace::for_opening(home, "worker");
        traced.prepare();
        fs::create_dir(traced.path(Stage::Claimed)).unwrap();
        assert!(hold(home, "worker", "worker", 100).unwrap().is_some());
    }
}
