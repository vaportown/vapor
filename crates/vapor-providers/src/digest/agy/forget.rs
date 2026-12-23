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
