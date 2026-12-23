// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::exchange;
use crate::claude_usage::PrivateTempDir;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, mpsc},
    time::{Duration, Instant, SystemTime},
};
use vapor_os::{
    command_output::capture,
    private_file::directory_identity,
    process::{ProgramVersion, program_version},
};

// Antigravity scans the whole list for each removal. One worker keeps those
// scans off the summary thread and prevents two from updating the list at once.
pub(super) fn enqueue(job: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: LazyLock<Option<mpsc::Sender<Job>>> = LazyLock::new(|| {
        let (send, jobs) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("summary-cleanup".into())
            .spawn(move || {
                for job in jobs {
                    job();
                }
            })
            .ok()?;
        Some(send)
    });
    if let Some(queue) = QUEUE.as_ref() {
        let _ = queue.send(Box::new(job));
    }
}

pub(super) fn later(
    home: PathBuf,
    program: PathBuf,
    version: ProgramVersion,
    id: String,
    began: SystemTime,
) {
    let brain = home.join(".gemini/antigravity-cli/brain");
    let folder = brain.join(&id);
    let Some(original) = identity(&folder) else {
        return;
    };
    enqueue(move || {
        // A queued job must not run a replacement CLI or remove a replacement folder.
        if identity(&folder) != Some(original)
            || program.metadata().ok().as_ref().and_then(program_version) != Some(version)
        {
            return;
        }
        let Ok(tmp) = PrivateTempDir::create() else {
            return;
        };
        let mut command = exchange::command(&home, &program, tmp.path());
        command
            .current_dir(tmp.path())
            .args(["conversations", "clean", "--yes"]);
        run(command, &brain, &id, began);
    });
}

fn identity(folder: &Path) -> Option<(u64, u64)> {
    directory_identity(&folder.symlink_metadata().ok()?)
}

// Match manager_turn::Forget, including its allowance for filesystem timestamps.
pub(super) fn run(mut command: Command, brain: &Path, id: &str, began: SystemTime) {
    let folder = brain.join(id);
    let Ok(at) = fs::symlink_metadata(&folder) else {
        return;
    };
    let Some(original) = directory_identity(&at) else {
        return;
    };
    let made = at.created().or_else(|_| at.modified());
    if made.is_ok_and(|made| made + Duration::from_secs(2) >= began) {
        let until = Instant::now() + Duration::from_secs(60);
        let _ = capture(command.arg(id), 1024 * 1024, || Instant::now() >= until);
        if identity(&folder) == Some(original) {
            let _ = fs::remove_dir_all(folder);
        }
    }
}
