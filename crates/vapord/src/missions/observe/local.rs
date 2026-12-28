// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reads-only] Names come from the saved definition. The shell
//! receives the bytes that matched the person's digest, never a path to reopen.
use super::*;
use crate::child::{Keep, collect_output};
use std::{
    io::{ErrorKind, Read},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command, time::Instant};
use vapor_os::private_file::{entries_below, open_regular_below, verified_script};
use vapor_proto::watches::allowed_file_name;

const READ: &str = "Cannot read this project path.";
const SCRIPT: &str = "The approved script changed or is unavailable.";
const FAILED: &str = "The probe failed or exceeded its limits.";

pub(super) fn observe(root: &Path, s: &Source) -> Reading {
    if !root.is_absolute() || !root.is_dir() || s.check().is_err() {
        return Err(READ);
    }
    if s.kind == Kind::Git {
        return git(root, s);
    }
    let path = Path::new(&s.target);
    if s.kind == Kind::Command {
        let bytes = verified_script(root, path, &s.sha256).map_err(|_| SCRIPT)?;
        let mut command = program("/bin/sh", root);
        command.arg("-s");
        let out = run(command, Some(&bytes))?;
        return scalar(s, out.trim_end_matches(['\r', '\n']));
    }
    if s.kind == Kind::Directory {
        let mut names = match entries_below(root, path, 4096) {
            Err(e) if e.kind() == ErrorKind::NotFound => return reading(s, "missing", false),
            other => other.map_err(|_| "Cannot list this directory within 4,096 entries.")?,
        };
        names.retain(|name| std::str::from_utf8(name).is_ok_and(allowed_file_name));
        names.sort_unstable();
        let mut stamp = Sha256::new();
        for name in &names {
            stamp.update(name);
            stamp.update([0]); // NUL cannot appear in a directory entry.
        }
        let mut result = reading(s, &names.len().to_string(), true)?;
        result.stamp = format!("directory:{:x}", stamp.finalize());
        return Ok(result);
    }
    if s.kind != Kind::File {
        return Err(READ);
    }
    let file = match open_regular_below(root, path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return reading(s, "missing", false),
        other => other.map_err(|_| READ)?,
    };
    if s.test != Test::Changed {
        return reading(s, "exists", true);
    }
    const MAX: u64 = 1024 * 1024;
    let before = file.metadata().map_err(|_| READ)?;
    let mut bytes = Vec::new();
    (&file)
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| READ)?;
    if bytes.len() as u64 > MAX {
        return Err("The file exceeds the observer's size limit.");
    }
    let after = file.metadata().map_err(|_| READ)?;
    if before.len() != bytes.len() as u64
        || after.len() != before.len()
        || before.modified().ok() != after.modified().ok()
    {
        return Err("The file changed while Vapor read it.");
    }
    let mut result = reading(s, "exists", true)?;
    result.stamp = format!("file:{}", digest(&bytes));
    Ok(result)
}

fn git(root: &Path, s: &Source) -> Reading {
    const REF: &str = "Cannot resolve this project ref.";
    let dot = vapor_os::paths::dot_git(root)
        .map_err(|_| REF)?
        .ok_or(REF)?;
    if dot.symlink_metadata().map_err(|_| REF)?.is_symlink() {
        return Err(REF);
    }
    let mut cmd = program("/usr/bin/git", root);
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
        ])
        .arg(format!("{}^{{commit}}", s.target));
    let output = run(cmd, None).map_err(|_| REF)?;
    let sha = output.trim_end();
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(REF);
    }
    reading(s, sha, true)
}

fn program(path: &str, root: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    vapor_os::process::own_group(cmd.as_std_mut());
    cmd
}

fn run(mut cmd: Command, script: Option<&[u8]>) -> Result<String, &'static str> {
    const LIMIT: u64 = 4096;
    runtime()?.block_on(async {
        let deadline = Instant::now() + TIMEOUT;
        if script.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|_| FAILED)?;
        // The hook helper adds a newline to a text payload. Take stdin here
        // to send the exact bytes while the helper drains output and reaps.
        let stdin = child.stdin.take();
        let write = async move {
            if let Some(bytes) = script {
                let mut input = stdin.ok_or(FAILED)?;
                tokio::time::timeout_at(deadline, input.write_all(bytes))
                    .await
                    .map_err(|_| FAILED)?
                    .map_err(|_| FAILED)?;
            }
            Ok::<_, &'static str>(())
        };
        let (sent, output) = tokio::join!(
            write,
            collect_output(
                &mut child,
                "",
                deadline,
                "mission probe",
                Keep::Truncate(LIMIT + 1)
            )
        );
        sent?;
        let output = output.map_err(|_| FAILED)?;
        if !output.status.success()
            || output.stdout.len() as u64 > LIMIT
            || output.stdout.contains('\u{fffd}')
        {
            return Err(FAILED);
        }
        Ok(output.stdout)
    })
}
