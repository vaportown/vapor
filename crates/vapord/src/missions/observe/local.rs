// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reads-only] Names come from the saved definition. The shell
//! receives the bytes that matched the person's digest, never a path to reopen.
use super::*;
use crate::child::{Keep, ProcessOutput, Stopped, collect_output};
use std::{
    io::{ErrorKind, Read},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command, time::Instant};
use vapor_os::private_file::{entries_below, open_regular_below, verified_script};
use vapor_proto::watches::allowed_file_name;

pub(super) const READ: &str = "Cannot read this project path.";
const SCRIPT: &str = "The approved script changed or is unavailable.";
const FAILED: &str = "The probe failed or exceeded its limits.";
pub(super) const REF: &str = "Cannot resolve this project ref.";
const TIMED_OUT: &str = "The probe reached its time limit. The result is unknown.";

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
        // Only the approved script gets credential-free routes. Git and
        // the other project reads keep their offline environment.
        command.envs(vapor_providers::proxy::observer()?).arg("-s");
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
    git_reading(s, &run(cmd, None)?)
}

fn git_reading(s: &Source, output: &str) -> Reading {
    let sha = output.trim_end_matches(['\r', '\n']);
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

// The manager needs to tell a slow probe from a ref Git could not resolve.
// Neither failure supplies a negative observation or a child diagnostic.
fn probe_output(
    sent: Result<(), &'static str>,
    output: Result<ProcessOutput, Stopped>,
) -> Result<ProcessOutput, &'static str> {
    match (sent, output) {
        // Reaping a timed-out child can break the pipe while a script is
        // still being written. Preserve the deadline in either direction.
        (_, Err(Stopped::TimedOut(_))) => Err(TIMED_OUT),
        (Err(why), _) => Err(why),
        (_, Err(Stopped::Failed(_))) => Err(FAILED),
        (Ok(()), Ok(output)) => Ok(output),
    }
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
                    .map_err(|_| TIMED_OUT)?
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
        let output = probe_output(sent, output)?;
        if !output.status.success() {
            return Err(if script.is_some() { FAILED } else { REF });
        }
        if output.stdout.len() as u64 > LIMIT || output.stdout.contains('\u{fffd}') {
            return Err(FAILED);
        }
        Ok(output.stdout)
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::source;
    use super::*;

    // [missions.reads-only] Validate the observation without invoking Git.
    #[test]
    fn git_requires_a_project_ref_and_one_complete_commit_id() {
        for name in ["--help", "HEAD:secret", "HEAD~1", "../other", "a b", ""] {
            assert!(source(Kind::Git, name).check().is_err());
        }
        let mut src = source(Kind::Git, "HEAD");
        src.test = Test::Eq;
        for length in [40, 64] {
            let sha = "a".repeat(length);
            src.value = sha.clone();
            assert!(src.check().is_ok());
            assert_eq!(
                git_reading(&src, &format!("{sha}\n")).unwrap().matched,
                Some(true)
            );
            assert_eq!(
                git_reading(&src, &"b".repeat(length)).unwrap().matched,
                Some(false)
            );
            for invalid in [
                sha[1..].into(),
                format!("{sha}\n{sha}"),
                format!(" {sha}"),
                "g".repeat(length),
            ] {
                assert_eq!(git_reading(&src, &invalid).unwrap_err(), REF);
            }
        }
    }

    // [missions.recover] A timeout needs another reading, not a negative result.
    #[test]
    fn a_timed_out_probe_preserves_uncertainty_and_keeps_child_errors_private() {
        for (sent, why, message) in [
            (Ok(()), Stopped::TimedOut("private".into()), TIMED_OUT),
            (Ok(()), Stopped::Failed("private".into()), FAILED),
            (Err(FAILED), Stopped::TimedOut("private".into()), TIMED_OUT),
            (Err(TIMED_OUT), Stopped::Failed("private".into()), TIMED_OUT),
        ] {
            let Err(problem) = probe_output(sent, Err(why)) else {
                panic!("A failed probe returned output");
            };
            let sample = unknown(problem);
            assert_eq!(sample.summary, message);
            assert_eq!(sample.matched, None);
            assert!(sample.stamp.is_empty());
            assert_ne!(sample.summary, REF);
            assert!(!sample.summary.contains("private"));
        }
    }
}
