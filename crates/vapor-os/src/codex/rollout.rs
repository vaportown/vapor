// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A writer observation is local to one wrapper, its sole direct child,
//! the enrolled profile, and the inode the child actually has open.

use crate::import_file::{FileVersion, ImportFile};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(PartialEq, Eq)]
pub struct Writer {
    wrapper: (u32, String),
    child: (u32, String),
    profile: (u64, u64),
    path: PathBuf,
    file: (u64, u64),
}

#[derive(PartialEq)]
pub struct Rollout {
    pub writer: Writer,
    version: FileVersion,
}

#[cfg(unix)]
fn owned_directory(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.symlink_metadata().ok()?;
    // SAFETY: geteuid only returns the calling process's effective uid.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return None;
    }
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn owned_directory(_: &Path) -> Option<(u64, u64)> {
    None
}

fn rollout_name(root: &Path, path: &Path, thread: &str) -> Option<()> {
    let relative = path.strip_prefix(root).ok()?.to_str()?;
    let date = relative.get(..10)?;
    let time = relative.get(30..38)?;
    if !date.bytes().enumerate().all(|(i, b)| {
        if i == 4 || i == 7 {
            b == b'/'
        } else {
            b.is_ascii_digit()
        }
    }) || !time.bytes().enumerate().all(|(i, b)| {
        if i == 2 || i == 5 {
            b == b'-'
        } else {
            b.is_ascii_digit()
        }
    }) || relative
        != format!(
            "{date}/rollout-{}T{time}-{thread}.jsonl",
            date.replace('/', "-")
        )
    {
        return None;
    }
    Some(())
}

/// Open only the single named rollout written by this local client. A shell,
/// helper or nested tool is never followed to another process.
pub fn active_rollout(
    wrapper: u32,
    profile: &Path,
    thread: &str,
    cap: u64,
    deadline: Instant,
) -> Option<(Rollout, ImportFile)> {
    if wrapper == 0
        || thread.len() != 36
        || !profile.is_absolute()
        || Instant::now() >= deadline
        || profile.canonicalize().ok()?.as_os_str() != profile.as_os_str()
    {
        return None;
    }
    let root = profile.join("sessions");
    let profile_id = owned_directory(profile)?;
    owned_directory(&root)?;
    let (birth, child, writers) = crate::process::owned_child_writers(wrapper, deadline)?;
    let mut candidates = writers.into_iter().filter(|(name, _)| {
        name.extension().is_some_and(|s| s == "jsonl") && name.starts_with(&root)
    });
    let (path, file) = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    rollout_name(&root, &path, thread)?;
    for dir in path.ancestors().skip(1).take(3) {
        owned_directory(dir)?;
    }
    let source = crate::import_file::open_for_import(&path, cap).ok()?;
    let version = source.private_version(file)?;
    if Instant::now() >= deadline {
        return None;
    }
    let writer = Writer {
        wrapper: (wrapper, birth),
        child,
        profile: profile_id,
        path,
        file,
    };
    Some((Rollout { writer, version }, source))
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        os::unix::fs::{PermissionsExt, symlink},
        process::{Command, Stdio},
        time::Duration,
    };

    #[test]
    fn only_the_live_clients_unchanged_private_rollout_belongs_to_a_wrapper() {
        crate::isolated_ownership_test(|| {
            let temp = tempfile::tempdir().unwrap();
            let profile = temp.path().canonicalize().unwrap();
            let directory = profile.join("sessions/2026/12/17");
            fs::create_dir_all(&directory).unwrap();
            let thread = "11111111-2222-4333-8444-555555555555";
            let path = directory.join(format!("rollout-2026-12-17T12-34-56-{thread}.jsonl"));
            let mut client = Command::new("/bin/sh")
                .args([
                    "-c",
                    r#"umask 077; exec 3>> "$1"; echo record >&3; printf x; read line || :"#,
                    "client",
                ])
                .arg(&path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut status = client.stdout.take().unwrap();
            crate::process::wait_readable(&status, Duration::from_secs(3)).unwrap();
            status.read_exact(&mut [0]).unwrap();
            let open = |profile: &Path, thread: &str, cap| {
                active_rollout(
                    std::process::id(),
                    profile,
                    thread,
                    cap,
                    Instant::now() + Duration::from_secs(1),
                )
            };
            let observe = || open(&profile, thread, 512);
            let (original, mut input) = observe().expect("owned writer");
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"record\n");
            assert!(observe().unwrap().0 == original);
            assert!(open(&profile, "22222222-2222-4333-8444-555555555555", 512).is_none());
            assert!(open(&profile, thread, 2).is_none());
            let alias = profile.join("alias");
            symlink(&profile, &alias).unwrap();
            assert!(open(&alias, thread, 512).is_none());
            // Creation and both chmods can share one filesystem tick. Wait
            // for a later ctime on a scratch inode without touching the rollout.
            let ctime = |meta: &fs::Metadata| crate::private_file::file_change_time(meta).unwrap();
            let before = fs::metadata(&path).unwrap();
            let clock = tempfile::tempfile_in(&profile).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut probe = clock.metadata().unwrap();
            while ctime(&probe) <= ctime(&before) {
                assert!(Instant::now() < deadline, "ctime did not advance");
                clock.set_len(1 - probe.len()).unwrap();
                std::thread::yield_now();
                probe = clock.metadata().unwrap();
            }
            drop(clock);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(observe().is_none());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let changed = observe().unwrap().0;
            let after = fs::metadata(&path).unwrap();
            assert!(changed.writer == original.writer);
            assert_eq!(before.len(), after.len());
            assert_eq!(before.modified().unwrap(), after.modified().unwrap());
            assert_ne!(ctime(&before), ctime(&after));
            assert!(changed != original);
            let other = directory.join("other");
            fs::hard_link(&path, &other).unwrap();
            assert!(observe().is_none());
            fs::remove_file(&other).unwrap();
            // Darwin can still report the removed alias for the open vnode.
            // Resolve the remaining name and check the original inode and
            // single link before starting the independent replacement case.
            let remaining = crate::import_file::open_for_import(&path, 512).unwrap();
            assert!(remaining.private_version(original.writer.file).is_some());
            drop(remaining);
            let (restored, mut opened) = observe().expect("sole writer at the surviving path");
            assert!(restored.writer == original.writer);
            fs::rename(&path, &other).unwrap();
            crate::private_file::open(&path, crate::private_file::Create::New)
                .unwrap()
                .write_all(&bytes)
                .unwrap();
            assert!(opened.read_to_end(&mut bytes).is_err());
            assert!(observe().is_none());
            drop(client.stdin.take());
            assert!(client.wait().unwrap().success());
            assert!(observe().is_none());
        });
    }
}
