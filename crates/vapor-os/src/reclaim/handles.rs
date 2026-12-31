// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Inspect open files by device and inode. Names can change during staging
//! and a process can hold a file through another spelling of its path.

use crate::private_file::directory_identity;
use std::collections::HashSet;
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

type Identity = (u64, u64);
const UNKNOWN: &str = "Vapor couldn't verify open files. Check that the system lsof works.";
const BUSY: &str = "A process has a file or folder open in this folder.";

pub(super) fn check(
    root: &Path,
    parent: &OwnedFd,
    ids: &HashSet<Identity>,
) -> Result<(), &'static str> {
    // Keep a descriptor outside the cache open as a positive control. An
    // empty search or a list for the wrong volume must never permit removal.
    let control = File::from(parent.try_clone().map_err(|_| UNKNOWN)?);
    let identity = directory_identity(&control.metadata().map_err(|_| UNKNOWN)?).ok_or(UNKNOWN)?;
    if ids.is_empty() || ids.iter().any(|id| id.0 != identity.0) {
        return Err(UNKNOWN);
    }

    // Ask only for descriptors and numeric identities on this filesystem.
    // +D would walk the directory again by name and could miss a moved file.
    let path = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|name| Path::new(name).is_file())
        .ok_or(UNKNOWN)?;
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("LC_ALL", "C")
        .current_dir("/")
        .args(["-nP", "-F0fDi", "+f", "--"])
        .arg(volume(root, &control).ok_or(UNKNOWN)?);
    let deadline = Instant::now() + Duration::from_secs(15);
    let result =
        crate::command_output::capture(&mut cmd, 16 * 1024 * 1024, || Instant::now() >= deadline)
            .map_err(|_| UNKNOWN)?;
    if !result.status.success() || !result.stderr.is_empty() {
        return Err(UNKNOWN);
    }
    verify(&result.stdout, ids, control.as_raw_fd(), identity)
}

// On macOS a path can cross a firmlink. Its first ancestor on the same
// device need not be the mount point that lsof expects.
#[cfg(target_os = "macos")]
fn volume(_root: &Path, control: &File) -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let bytes = rustix::fs::fstatfs(control)
        .ok()?
        .f_mntonname
        .map(|c| c as u8);
    let name = CStr::from_bytes_until_nul(&bytes).ok()?;
    let path = Path::new(OsStr::from_bytes(name.to_bytes()));
    path.is_absolute().then(|| path.to_owned())
}

#[cfg(target_os = "linux")]
fn volume(root: &Path, control: &File) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let device = control.metadata().ok()?.dev();
    let mut path = root;
    while let Some(parent) = path.parent() {
        if parent.metadata().ok()?.dev() != device {
            break;
        }
        path = parent;
    }
    Some(path.to_owned())
}

// With -F0 each process or file record ends in a newline and each field
// ends in NUL. The volume filter lets us require both numbers for every file.
fn verify(
    output: &[u8],
    ids: &HashSet<Identity>,
    control_fd: i32,
    control: Identity,
) -> Result<(), &'static str> {
    let output = std::str::from_utf8(output).map_err(|_| UNKNOWN)?;
    let mut pid = None;
    let mut confirmed = false;
    let mut needs_file = false;
    for record in output.strip_suffix('\n').ok_or(UNKNOWN)?.split('\n') {
        let record = record.strip_suffix('\0').ok_or(UNKNOWN)?;
        if let Some(number) = record.strip_prefix('p') {
            if needs_file {
                return Err(UNKNOWN);
            }
            needs_file = true;
            pid = Some(number.parse::<u32>().map_err(|_| UNKNOWN)?);
            continue;
        }
        needs_file = false;
        let (fd, fields) = record.split_once('\0').ok_or(UNKNOWN)?;
        let fd = fd
            .strip_prefix('f')
            .filter(|s| !s.is_empty())
            .ok_or(UNKNOWN)?;
        let mut device = None;
        let mut inode = None;
        for field in fields.split('\0') {
            if let Some(hex) = field.strip_prefix("D0x").filter(|_| device.is_none()) {
                device = Some(u64::from_str_radix(hex, 16).map_err(|_| UNKNOWN)?);
            } else if let Some(number) = field.strip_prefix('i').filter(|_| inode.is_none()) {
                inode = Some(number.parse::<u64>().map_err(|_| UNKNOWN)?);
            } else {
                return Err(UNKNOWN);
            }
        }
        let identity = (device.ok_or(UNKNOWN)?, inode.ok_or(UNKNOWN)?);
        if ids.contains(&identity) {
            return Err(BUSY);
        }
        if pid.ok_or(UNKNOWN)? == std::process::id()
            && identity == control
            && fd.parse::<i32>() == Ok(control_fd)
        {
            confirmed = true;
        }
    }
    (confirmed && !needs_file).then_some(()).ok_or(UNKNOWN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(records: &str) -> Result<(), &'static str> {
        let output = format!("p{}\0\n{records}", std::process::id());
        verify(output.as_bytes(), &HashSet::from([(10, 22)]), 3, (10, 21))
    }

    const CONTROL: &str = "f3\0D0xa\0i21\0\n";

    #[test]
    fn open_descriptors_working_directories_and_mapped_files_block_removal() {
        assert_eq!(scan(&format!("{CONTROL}f4\0D0xb\0i22\0\n")), Ok(()));
        for fd in ["4", "cwd", "txt", "mem"] {
            let rows = format!("{CONTROL}p42\0\nf{fd}\0i22\0D0xA\0\n");
            assert_eq!(scan(&rows), Err(BUSY));
        }
    }

    #[test]
    fn incomplete_reports_and_unconfirmed_controls_are_unknown() {
        for end in 0..CONTROL.len() {
            assert_eq!(scan(&CONTROL[..end]), Err(UNKNOWN));
        }
        let other = std::process::id().wrapping_add(1);
        let rows = format!("f4\0D0xa\0i21\0\np{other}\0\n{CONTROL}");
        assert_eq!(scan(&rows), Err(UNKNOWN));
        for input in [
            "f4\0D0xa\0i21\0\n",
            "f3\0D0xb\0i21\0\n",
            "f3\0D0xa\0i21\n",
            "f3\0D0xa\0D0xb\0i21\0\n",
            "f3\0D0xa\0i21\0\np4\0\n",
            "f3\0D0xa\0i21\0\nf4\0D0xa\0\n",
            "f3\0D0xa\0i21\0\nf4\0D0xa\0i?\0\n",
        ] {
            assert_eq!(scan(input), Err(UNKNOWN));
        }
    }
}
