// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read as _, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use super::StagedTreeCopy;

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
const PRIVATE_DIR: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::XUSR);
const PRIVATE_FILE: Mode = Mode::RUSR.union(Mode::WUSR);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn copy_subtrees(
    source: &Path,
    destination: &Path,
    source_parts: &[&str],
    destination_parts: &[&str],
    folders: &[&str],
    depth: usize,
) -> io::Result<StagedTreeCopy> {
    if source_parts
        .iter()
        .chain(destination_parts)
        .chain(folders)
        .any(|part| part.is_empty() || matches!(*part, "." | "..") || part.contains('/'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file name",
        ));
    }

    let mut copied = StagedTreeCopy::default();
    let mut src = match fs::open(source, DIR_FLAGS, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(copied),
        Err(err) => return Err(err.into()),
    };
    for part in source_parts {
        src = match fs::openat(&src, *part, DIR_FLAGS | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(copied),
            Err(err) => return Err(err.into()),
        };
    }

    let mut dest = None;
    for folder in folders {
        let Ok(from) = fs::openat(&src, *folder, DIR_FLAGS | OFlags::NOFOLLOW, Mode::empty())
        else {
            continue;
        };
        if dest.is_none() {
            std::fs::create_dir_all(destination)?;
            let mut root = Arc::new(fs::open(destination, DIR_FLAGS, Mode::empty())?);
            for part in destination_parts {
                root = open_destination(&root, &CString::new(*part)?, &mut copied)?;
            }
            dest = Some(root);
        }
        let parent = dest.as_ref().expect("opened the destination");
        match open_destination(parent, &CString::new(*folder)?, &mut copied) {
            Ok(to) => copy_dir(&from, &to, depth, &mut copied),
            Err(_) => copied.report.skipped += 1,
        }
    }
    Ok(copied)
}

pub(super) struct Created {
    parent: Arc<OwnedFd>,
    name: CString,
    stamp: fs::Stat,
    digest: Option<[u8; 32]>,
}

impl Created {
    fn matches(&self, stamp: &fs::Stat) -> bool {
        self.stamp.st_dev == stamp.st_dev
            && self.stamp.st_ino == stamp.st_ino
            && (self.digest.is_none()
                || (self.stamp.st_size == stamp.st_size
                    && self.stamp.st_mtime == stamp.st_mtime
                    && self.stamp.st_mtime_nsec == stamp.st_mtime_nsec))
    }

    pub(super) fn take_back(self) {
        let parent = &*self.parent;
        let name = self.name.as_c_str();
        let inspect = |name| fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW);
        if !inspect(name).is_ok_and(|stamp| self.matches(&stamp)) {
            return;
        }
        let Some(digest) = self.digest else {
            let _ = fs::unlinkat(parent, name, AtFlags::REMOVEDIR);
            return;
        };
        // Move the name aside and check again before removing it. If it was
        // replaced meanwhile, restore the moved entry without replacing a new
        // name a concurrent writer may have created.
        let Ok((temp, file)) = create_temporary(parent) else {
            return;
        };
        drop(file);
        let temporary = temp.as_str();
        if fs::renameat(parent, name, parent, temporary).is_err() {
            let _ = fs::unlinkat(parent, temporary, AtFlags::empty());
            return;
        }
        let unchanged = fs::openat(parent, temporary, READ_FLAGS, Mode::empty())
            .ok()
            .filter(|file| fs::fstat(file).is_ok_and(|stamp| self.matches(&stamp)))
            .is_some_and(|file| {
                copy_and_hash(&mut File::from(file), io::sink())
                    .is_ok_and(|actual| actual == digest)
            });
        if unchanged || fs::linkat(parent, temporary, parent, name, AtFlags::empty()).is_ok() {
            let _ = fs::unlinkat(parent, temporary, AtFlags::empty());
        }
    }
}

fn open_destination(
    parent: &Arc<OwnedFd>,
    name: &CStr,
    copied: &mut StagedTreeCopy,
) -> rustix::io::Result<Arc<OwnedFd>> {
    let created = match fs::mkdirat(&**parent, name, PRIVATE_DIR) {
        Ok(()) => true,
        Err(Errno::EXIST) => false,
        Err(err) => return Err(err),
    };
    let fd = fs::openat(&**parent, name, DIR_FLAGS | OFlags::NOFOLLOW, Mode::empty())?;
    if created {
        copied.created.push(Created {
            parent: Arc::clone(parent),
            name: name.to_owned(),
            stamp: fs::fstat(&fd)?,
            digest: None,
        });
    }
    Ok(Arc::new(fd))
}

fn copy_dir(from: &OwnedFd, to: &Arc<OwnedFd>, depth: usize, copied: &mut StagedTreeCopy) {
    let Ok(entries) = Dir::read_from(from) else {
        copied.report.skipped += 1;
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            copied.report.skipped += 1;
            continue;
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let kind = fs::statat(from, name, AtFlags::SYMLINK_NOFOLLOW)
            .map(|stat| FileType::from_raw_mode(stat.st_mode));
        match kind {
            Ok(FileType::Directory) if depth > 1 => {
                match fs::openat(from, name, DIR_FLAGS | OFlags::NOFOLLOW, Mode::empty())
                    .and_then(|src| open_destination(to, name, copied).map(|dst| (src, dst)))
                {
                    Ok((src, dst)) => copy_dir(&src, &dst, depth - 1, copied),
                    Err(_) => copied.report.skipped += 1,
                }
            }
            Ok(FileType::RegularFile) if depth > 0 => match copy_file(from, to, name) {
                Ok(Some((stamp, digest))) => {
                    copied.report.copied += 1;
                    copied.created.push(Created {
                        parent: Arc::clone(to),
                        name: name.to_owned(),
                        stamp,
                        digest: Some(digest),
                    });
                }
                Ok(None) => copied.report.kept += 1,
                Err(_) => copied.report.skipped += 1,
            },
            _ => copied.report.skipped += 1,
        }
    }
}

const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

fn copy_and_hash(reader: &mut File, mut out: impl Write) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = [0; 32 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().into());
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
    }
}

fn copy_file(
    from: &OwnedFd,
    to: &OwnedFd,
    name: &CStr,
) -> io::Result<Option<(fs::Stat, [u8; 32])>> {
    if fs::statat(to, name, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
        return Ok(None);
    }
    let mut reader = File::from(fs::openat(from, name, READ_FLAGS, Mode::empty())?);
    if !reader.metadata()?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let (temp, mut file) = create_temporary(to)?;
    let written = (|| -> io::Result<Option<(fs::Stat, [u8; 32])>> {
        let digest = copy_and_hash(&mut reader, &mut file)?;
        file.sync_all()?;
        let stamp = fs::fstat(&file)?;
        match fs::linkat(to, temp.as_str(), to, name, AtFlags::empty()) {
            Ok(()) => Ok(Some((stamp, digest))),
            Err(Errno::EXIST) => Ok(None),
            Err(err) => Err(err.into()),
        }
    })();
    let _ = fs::unlinkat(to, temp.as_str(), AtFlags::empty());
    written
}

fn create_temporary(parent: &OwnedFd) -> io::Result<(String, File)> {
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".vapor-carry-{}-{seq}.tmp", std::process::id());
        match fs::openat(
            parent,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            PRIVATE_FILE,
        ) {
            Ok(fd) => return Ok((name, File::from(fd))),
            Err(Errno::EXIST) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}
