// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Best-effort observations of a mission worker's opening. Only the daemon
//! prepares a trace. Each file holds the first recorded Unix millisecond for
//! that stage. A full queue, an unavailable writer, or process exit can lose
//! observations. The writer has no part in the launch or claim decision.
//!
//! A pane notice can arrive without an open reply. A gap between the pane
//! notice and wrapper entry can include login shell and executable startup.
//! Rex can send again with the same opening key after a missing-group reply.
//! The first milestones of that opening cannot time an individual Rex call.
//! Missing or invalid timestamps leave their stages unknown.

use super::{Create, private_file, starts};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, SystemTime};

const QUEUE_CAPACITY: usize = 256;
static WRITER: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();

enum Job {
    Record(Observation),
    #[cfg(any(test, feature = "timing-test-support"))]
    Pause {
        reached: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    },
}

/// Start once per process, before a daemon serves requests or a wrapper runs.
/// The detached writer is never flushed or joined at process exit.
pub fn start() {
    WRITER.get_or_init(|| {
        let (send, receive) = mpsc::sync_channel(QUEUE_CAPACITY);
        std::thread::Builder::new()
            .name("vapor-opening-timing".into())
            .spawn(move || {
                for job in receive {
                    match job {
                        Job::Record(observation) => observation.write(),
                        #[cfg(any(test, feature = "timing-test-support"))]
                        Job::Pause { reached, resume } => {
                            let _ = reached.send(());
                            let _ = resume.recv();
                        }
                    }
                }
            })
            .ok()
            .map(|_| send)
    });
}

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
        self.record(Stage::Prepared);
    }

    pub fn record(&self, stage: Stage) {
        self.record_at(stage, SystemTime::now());
    }

    pub fn record_at(&self, stage: Stage, at: SystemTime) {
        if let Some(Some(send)) = WRITER.get()
            && self.home.is_absolute()
        {
            let _ = send.try_send(Job::Record(Observation {
                home: self.home.to_owned(),
                reference: self.reference.clone(),
                stage,
                at,
            }));
        }
    }

    fn path(&self, stage: Stage) -> PathBuf {
        folder(self.home).join(format!("{}.{}", self.reference, stage.file_name()))
    }
}

struct Observation {
    home: PathBuf,
    reference: String,
    stage: Stage,
    at: SystemTime,
}

impl Observation {
    fn write(self) {
        let trace = Trace {
            home: &self.home,
            reference: self.reference,
        };
        let Ok(at) = self.at.duration_since(SystemTime::UNIX_EPOCH) else {
            return;
        };
        let prepared = trace.path(Stage::Prepared);
        if matches!(self.stage, Stage::Prepared) {
            if private_file::create_dir(&folder(&self.home), true).is_err() {
                return;
            }
        } else if read_stamp(&prepared).is_none() {
            return;
        }
        let path = trace.path(self.stage);
        if fs::symlink_metadata(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            let _ = publish(&path, |file| writeln!(file, "{}", at.as_millis()));
        }
    }
}

fn read_stamp(path: &Path) -> Option<u128> {
    let mut text = String::new();
    private_file::open_regular(path)
        .ok()?
        .take(32)
        .read_to_string(&mut text)
        .ok()?;
    let digits = text.strip_suffix('\n')?;
    if text.len() == 32 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn publish(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let temporary = path.with_file_name(format!(".pending-{:032x}", rand::random::<u128>()));
    let mut file = private_file::open(&temporary, Create::New)?;
    let written = write(&mut file);
    drop(file);
    // A complete record takes the final name atomically, without replacing a winner.
    let result = written.and_then(|()| fs::hard_link(&temporary, path));
    let _ = fs::remove_file(temporary);
    result
}

/// This is the first boundary the wrapper can observe without changing the pane command.
pub fn wrapper_entered() {
    let at = SystemTime::now();
    let opening = std::env::var(super::OPENING).ok();
    let argument = std::env::args_os().nth(2);
    record_wrapper_entry(
        opening.as_deref(),
        argument.as_deref(),
        vapor_os::paths::local_client_home,
        at,
    );
}

fn record_wrapper_entry(
    opening: Option<&str>,
    argument: Option<&OsStr>,
    home: impl FnOnce() -> Option<PathBuf>,
    at: SystemTime,
) {
    if let Some(opening) = opening
        && argument == Some(OsStr::new("--task"))
        && let Some(home) = home()
    {
        start();
        Trace::for_opening(&home, opening).record_at(Stage::WrapperEntered, at);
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
        let Some(name) = name.to_str() else { continue };
        let pending = name
            .strip_prefix(".pending-")
            .is_some_and(|nonce| nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        let path = entry.path();
        let metadata = if pending {
            // A process can exit after linking the marker and before removing its staging name.
            private_file::open_regular(&path).ok().and_then(|file| {
                private_file::owned_private_regular(&file)
                    .ok()?
                    .then_some(())?;
                file.metadata().ok()
            })
        } else if name.split_once('.').is_some_and(|(key, stage)| {
            valid_reference(key)
                && !stage.is_empty()
                && stage.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        }) {
            private_file::owned_single_file(&path).ok().flatten()
        } else {
            None
        };
        if metadata.is_some_and(|m| {
            m.modified()
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|elapsed| elapsed >= age)
        }) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(any(test, feature = "timing-test-support"))]
#[doc(hidden)]
pub mod test_support {
    use super::*;

    /// Stop the writer after all preceding observations. Dropping the returned
    /// sender releases it, including when an assertion panics.
    pub fn stall() -> mpsc::Sender<()> {
        start();
        let (reached, ready) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        WRITER
            .get()
            .unwrap()
            .as_ref()
            .unwrap()
            .send(Job::Pause { reached, resume })
            .unwrap();
        ready.recv().unwrap();
        release
    }

    pub fn drain() {
        drop(stall());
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
        start();

        first.record(Stage::WrapperEntered);
        test_support::drain();
        assert!(
            !first.path(Stage::WrapperEntered).exists(),
            "no daemon trace"
        );
        first.prepare();
        let at = |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
        first.record_at(Stage::RexDispatched, at(100));
        first.record_at(Stage::RexDispatched, at(200));
        test_support::drain();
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
        test_support::drain();
        assert!(!retry.path(Stage::RexPane).exists());
        assert!(!retry.path(Stage::WrapperEntered).exists());

        first.record_at(Stage::WrapperEntered, at(700));
        assert!(hold(home, "worker", "worker", 100).unwrap().is_none());
        test_support::drain();
        assert!(first.path(Stage::ClaimDenied).is_file());
        assert!(!first.path(Stage::Claimed).exists());

        retry.record_at(Stage::WrapperEntered, at(800));
        let claimed = hold(home, "worker", "worker-retry", 101).unwrap().unwrap();
        assert!(hold(home, "worker", "worker-retry", 102).unwrap().is_none());
        test_support::drain();
        assert!(retry.path(Stage::Claimed).is_file());
        assert!(retry.path(Stage::ClaimDenied).is_file());
        claimed.unlock().unwrap();
        assert!(hold(home, "worker", "worker-retry", 103).unwrap().is_none());
    }

    #[test]
    fn a_failed_timing_write_leaves_the_claim_available() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let traced = Trace::for_opening(home, "worker");
        start();
        traced.prepare();
        test_support::drain();
        let path = traced.path(Stage::Claimed);
        let error = publish(&path, |file| {
            file.write_all(b"12")?;
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(!path.exists(), "a failed write must not reserve the stage");
        assert!(hold(home, "worker", "worker", 100).unwrap().is_some());
        test_support::drain();
        assert!(read_stamp(&path).is_some());
        fs::write(&path, "12").unwrap();
        assert_eq!(read_stamp(&path), None);
    }

    #[test]
    fn wrapper_entry_requires_the_task_argument_and_a_prepared_opening() {
        let temp = tempfile::tempdir().unwrap();
        let home = || Some(temp.path().to_owned());
        let trace = Trace::for_opening(temp.path(), "worker");
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(123);
        let enter = |arg| record_wrapper_entry(Some("worker"), Some(OsStr::new(arg)), home, at);
        let path = trace.path(Stage::WrapperEntered);
        enter("--task");
        test_support::drain();
        assert!(!path.exists(), "only the daemon prepares a trace");
        trace.prepare();
        test_support::drain();
        enter("--version");
        test_support::drain();
        assert!(!path.exists());
        fs::write(trace.path(Stage::Prepared), "12").unwrap();
        enter("--task");
        test_support::drain();
        assert!(!path.exists(), "an incomplete preparation is unknown");
        fs::remove_file(trace.path(Stage::Prepared)).unwrap();
        trace.prepare();
        enter("--task");
        test_support::drain();
        assert_eq!(read_stamp(&path), Some(123));
    }
}
