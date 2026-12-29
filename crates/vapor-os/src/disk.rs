// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A single reading of the filesystem that would hold a job's scratch files.
//! Keep the directory open across the access and space checks. Results are
//! advisory: neither a reservation nor a guarantee that a later write succeeds.

use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Space {
    pub available_bytes: u64,
    pub total_bytes: u64,
    /// Identity of the directory whose descriptor supplied this reading.
    pub identity: (u64, u64),
    /// At least one component of the requested directory was missing.
    pub ancestor: bool,
}

/// Measure the closest existing directory. Never skip past a denial, a file,
/// or a dangling link to report space on what could be a different mount.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn space(path: &Path) -> Option<Space> {
    use rustix::fs::{Access, AtFlags, Mode, OFlags, StatVfsMountFlags, accessat, fstatvfs, open};
    use rustix::io::Errno;
    use std::io::ErrorKind::NotFound;

    if path.as_os_str().is_empty() {
        return None;
    }
    // A trailing slash would make symlink_metadata follow a dangling link.
    // Components remove that slash and preserve parent traversal.
    let absolute: std::path::PathBuf = std::path::absolute(path).ok()?.components().collect();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    for (depth, dir) in absolute.ancestors().take(64).enumerate() {
        let fd = match open(dir, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT)
                if dir.file_name().is_some()
                    && dir.symlink_metadata().is_err_and(|e| e.kind() == NotFound) =>
            {
                continue;
            }
            Err(_) => return None,
        };
        accessat(
            &fd,
            ".",
            Access::WRITE_OK | Access::EXEC_OK,
            AtFlags::empty(),
        )
        .ok()?;
        let stat = fstatvfs(&fd).ok()?;
        if stat.f_flag.contains(StatVfsMountFlags::RDONLY)
            || stat.f_frsize == 0
            || stat.f_blocks == 0
            || stat.f_bfree > stat.f_blocks
            || stat.f_bavail > stat.f_bfree
        {
            return None;
        }
        let metadata = std::fs::File::from(fd).metadata().ok()?;
        return Some(Space {
            identity: crate::private_file::directory_identity(&metadata)?,
            available_bytes: stat.f_bavail.checked_mul(stat.f_frsize)?,
            total_bytes: stat.f_blocks.checked_mul(stat.f_frsize)?,
            ancestor: depth != 0,
        });
    }
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn space(_path: &Path) -> Option<Space> {
    None
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn missing_directories_need_an_unambiguous_parent() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let here = space(dir).unwrap();
        assert!(!here.ancestor);
        assert!(here.total_bytes > 0 && here.total_bytes >= here.available_bytes);
        assert!(space(&dir.join("new/child")).unwrap().ancestor);
        assert!(!dir.join("new").exists());
        assert!(space(&dir.join("new/../child")).is_none());
        assert!(space(Path::new("")).is_none());
        assert!(space(&dir.join("new/".repeat(64))).is_none());
    }

    #[test]
    fn links_follow_the_scratch_mount_but_a_bad_target_never_uses_its_parent() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        symlink(dir, dir.join("redirect")).unwrap();
        assert!(!space(&dir.join("redirect")).unwrap().ancestor);
        assert!(space(&dir.join("redirect/new")).unwrap().ancestor);
        symlink(dir.join("missing"), dir.join("broken")).unwrap();
        symlink("loop", dir.join("loop")).unwrap();
        std::fs::write(dir.join("file"), []).unwrap();
        for bad in [
            "broken",
            "broken/",
            "broken/.",
            "broken/new",
            "file",
            "file/new",
            "loop",
        ] {
            assert_eq!(space(&dir.join(bad)), None, "{bad}");
        }
    }
}
