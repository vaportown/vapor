// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::claude_usage::PrivateTempDir;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Condvar, LazyLock, Mutex, mpsc},
    time::{Duration, Instant, SystemTime},
};
use vapor_os::{
    command_output::capture,
    private_file::directory_identity,
    process::{ProgramVersion, program_version},
};

// Count the running command too. It still needs the wrapper to read its output.
static PENDING: Mutex<usize> = Mutex::new(0);
static IDLE: Condvar = Condvar::new();

pub(crate) fn wait_for_idle(timeout: Duration) {
    if let Ok(pending) = PENDING.lock() {
        drop(IDLE.wait_timeout_while(pending, timeout, |count| *count != 0));
    }
}

/// Whether no Antigravity cleanup job is queued or currently running.
#[must_use]
pub fn is_quiet() -> bool {
    PENDING.lock().is_ok_and(|pending| *pending == 0)
}

// Summaries, managers, and reviewers update the same list, one removal at a time.
fn enqueue(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
        let (send, jobs) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().spawn(move || {
            for job in jobs {
                job();
                if let Ok(mut pending) = PENDING.lock() {
                    *pending -= 1;
                    if *pending == 0 {
                        IDLE.notify_all();
                    }
                }
            }
        });
        send
    });
    if let Ok(mut pending) = PENDING.lock()
        && QUEUE.send(Box::new(job)).is_ok()
    {
        *pending += 1;
    }
}

#[cfg(test)]
pub(crate) fn hold() -> impl FnOnce() {
    let (release, wait) = mpsc::channel();
    let (began, started) = mpsc::channel();
    enqueue(move || {
        began.send(std::thread::current().id()).unwrap();
        let _ = wait.recv();
    });
    let worker = started.recv().unwrap();
    assert_ne!(worker, std::thread::current().id());

    move || {
        release.send(()).unwrap();
        let (done, finished) = mpsc::channel();
        enqueue(move || done.send(std::thread::current().id()).unwrap());
        assert_eq!(finished.recv().unwrap(), worker);
    }
}

fn version(command: &Command) -> Option<ProgramVersion> {
    program_version(&Path::new(command.get_program()).metadata().ok()?)
}

pub(crate) fn started(command: &Command, name: &str) -> Option<(ProgramVersion, SystemTime)> {
    let file = command
        .get_current_dir()?
        .join(format!(".agents/agents/{name}.md"));
    started_at(command, &file)
}

// A fresh agent file or review folder gives us the filesystem's clock,
// including on filesystems that round timestamps.
pub(crate) fn started_at(command: &Command, marker: &Path) -> Option<(ProgramVersion, SystemTime)> {
    Some((version(command)?, marker.metadata().ok()?.modified().ok()?))
}

fn identity(folder: &Path, began: SystemTime) -> Option<(u64, u64)> {
    let at = folder.symlink_metadata().ok()?;
    let made = at.created().or_else(|_| at.modified()).ok()?;
    directory_identity(&at).filter(|_| made >= began)
}

pub(crate) fn later(
    mut command: Command,
    brain: PathBuf,
    id: String,
    (program, began): (ProgramVersion, SystemTime),
) {
    if !vapor_proto::is_conversation_id(&id) {
        return;
    }
    let folder = brain.join(&id);
    let Some(original) = identity(&folder, began) else {
        return;
    };
    enqueue(move || {
        // The caller discards its workspace when the turn returns.
        let Ok(tmp) = PrivateTempDir::create() else {
            return;
        };
        if !command.get_envs().any(|(k, _)| k == "TMPDIR") {
            command.env("TMPDIR", tmp.path());
        }
        command
            .current_dir(tmp.path())
            .args(["conversations", "clean", "--yes", &id]);
        let same = || identity(&folder, began) == Some(original);
        if same() && version(&command) == Some(program) {
            let until = Instant::now() + Duration::from_secs(60);
            let _ = capture(&mut command, 1024 * 1024, || Instant::now() >= until);
            if same() {
                let _ = std::fs::remove_dir_all(&folder);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_is_quiet_reflects_queued_and_running_cleanup() {
        const CHILD: &str = "VAPOR_TEST_FORGET_IS_QUIET";
        let name = std::thread::current()
            .name()
            .expect("libtest names its test threads")
            .to_owned();
        if std::env::var(CHILD).as_deref() != Ok(name.as_str()) {
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--test-threads=1", "--nocapture"])
                .env(CHILD, &name)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "isolated forget test failed: {stdout}{stderr}"
            );
            return;
        }

        assert!(is_quiet());
        let drain = hold();
        assert!(!is_quiet());

        let (ran_tx, ran_rx) = mpsc::channel();
        enqueue(move || {
            let _ = ran_tx.send(());
        });
        assert!(!is_quiet());

        drain();
        ran_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        wait_for_idle(Duration::from_secs(5));
        assert!(is_quiet());
    }
}
