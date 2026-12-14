// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Descriptor-relative operations for Vapor's private object store.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::Path;

pub struct ObjectDir(File);

fn one(name: &OsStr) -> io::Result<&OsStr> {
    if Path::new(name).file_name() != Some(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected one directory entry",
        ));
    }
    Ok(name)
}

#[cfg(unix)]
mod native {
    use super::*;
    use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
    use rustix::io::Errno;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    const DIR: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW);
    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NOCTTY);
    const PRIVATE_DIR: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::XUSR);

    fn owner(file: &File) -> io::Result<()> {
        // SAFETY: geteuid has no arguments or failure mode.
        if file.metadata()?.uid() == unsafe { libc::geteuid() } {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "store entry belongs to another user",
            ))
        }
    }

    impl ObjectDir {
        /// The caller supplies Vapor's data folder. Only its named store subtree is repaired.
        pub fn open(data: &Path, store: &str) -> io::Result<Self> {
            // If the application's data directory is new, make each new name durable.
            let mut missing = Vec::new();
            for ancestor in data.ancestors() {
                if ancestor.as_os_str().is_empty() || ancestor.try_exists()? {
                    break;
                }
                missing.push(ancestor);
            }
            crate::private_file::create_dir(data, true)?;
            for dir in missing.into_iter().rev() {
                let parent = dir
                    .parent()
                    .filter(|x| !x.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                File::open(parent)?.sync_all()?;
            }
            let parent = Self(File::from(fs::open(data, DIR, Mode::empty())?));
            parent.child(store.as_ref())
        }
        pub fn child(&self, name: &OsStr) -> io::Result<Self> {
            let name = one(name)?;
            let created = match fs::mkdirat(&self.0, name, PRIVATE_DIR) {
                Ok(()) => true,
                Err(Errno::EXIST) => false,
                Err(err) => return Err(err.into()),
            };
            let (dir, repaired) = self.existing_child(name)?;
            if created || repaired {
                self.sync()?;
            }
            Ok(dir)
        }
        pub fn existing_child(&self, name: &OsStr) -> io::Result<(Self, bool)> {
            let file = File::from(fs::openat(&self.0, one(name)?, DIR, Mode::empty())?);
            owner(&file)?;
            let repaired = file.metadata()?.mode() & 0o7777 != 0o700;
            if repaired {
                fs::fchmod(&file, PRIVATE_DIR)?;
            }
            Ok((Self(file), repaired))
        }
        /// Acquiring this lock opens a new description, so other threads and processes serialize.
        pub fn lock(&self) -> io::Result<File> {
            let fd = fs::openat(
                &self.0,
                ".write-lock",
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?;
            let file = File::from(fd);
            owner(&file)?;
            if !file.metadata()?.is_file() || file.metadata()?.nlink() != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid store lock",
                ));
            }
            fs::flock(&file, fs::FlockOperation::LockExclusive)?;
            Ok(file)
        }
        pub fn create(&self, name: &OsStr) -> io::Result<File> {
            Ok(File::from(fs::openat(
                &self.0,
                one(name)?,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::RUSR | Mode::WUSR,
            )?))
        }
        pub fn read(&self, name: &OsStr) -> io::Result<File> {
            let name = one(name)?;
            let before = fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "object is not a regular file",
                ));
            }
            let f = File::from(fs::openat(&self.0, name, READ, Mode::empty())?);
            owner(&f)?;
            let opened = f.metadata()?;
            if !opened.is_file()
                || before.st_dev as u64 != opened.dev()
                || before.st_ino != opened.ino()
                || opened.nlink() != 1
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "object is linked or changed",
                ));
            }
            Ok(f)
        }
        /// Move an entry without dereferencing it or replacing the destination.
        pub fn move_to(&self, name: &OsStr, dest: &Self, target: &OsStr) -> io::Result<()> {
            #[cfg(any(target_vendor = "apple", target_os = "linux"))]
            {
                fs::renameat_with(
                    &self.0,
                    one(name)?,
                    &dest.0,
                    one(target)?,
                    fs::RenameFlags::NOREPLACE,
                )?;
                Ok(())
            }
            #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
            {
                let _ = (name, dest, target);
                Err(crate::unsupported("immutable object publication"))
            }
        }
        /// Discard an incoming file only while this name still refers to the opened staging inode.
        pub fn discard(&self, name: &OsStr, opened: &File) -> io::Result<()> {
            let name = one(name)?;
            let current = fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let mine = fs::fstat(opened)?;
            if current.st_dev != mine.st_dev || current.st_ino != mine.st_ino {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "staging file was replaced",
                ));
            }
            Ok(fs::unlinkat(&self.0, name, AtFlags::empty())?)
        }
        pub fn entries(&self) -> io::Result<Vec<OsString>> {
            // Open a new directory description for each pass so its cursor starts at zero.
            let fd = fs::openat(&self.0, ".", DIR, Mode::empty())?;
            let mut names = Vec::new();
            for entry in Dir::new(fd)? {
                let entry = entry?;
                let name = entry.file_name().to_bytes();
                if name != b"." && name != b".." {
                    names.push(OsStr::from_bytes(name).to_owned());
                }
            }
            Ok(names)
        }
        pub fn sync(&self) -> io::Result<()> {
            self.0.sync_all()
        }
    }
    pub fn same_file(a: &File, b: &File) -> io::Result<bool> {
        let a = fs::fstat(a)?;
        let b = fs::fstat(b)?;
        Ok(a.st_dev == b.st_dev && a.st_ino == b.st_ino)
    }
    pub fn try_own(file: &File) -> io::Result<bool> {
        match fs::flock(file, fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(true),
            Err(Errno::WOULDBLOCK) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    pub fn read_only(file: &File) -> io::Result<bool> {
        owner(file)?;
        let m = file.metadata()?;
        if !m.is_file() || m.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid store file",
            ));
        }
        let repaired = m.mode() & 0o7777 != 0o400;
        if repaired {
            fs::fchmod(file, Mode::RUSR)?;
        }
        Ok(repaired)
    }
}

#[cfg(unix)]
pub use native::{read_only, same_file, try_own};

#[cfg(not(unix))]
mod other {
    use super::*;
    fn unavailable<T>() -> io::Result<T> {
        Err(crate::unsupported("private file storage"))
    }
    impl ObjectDir {
        pub fn open(_: &Path, _: &str) -> io::Result<Self> {
            unavailable()
        }
        pub fn lock(&self) -> io::Result<File> {
            unavailable()
        }
        pub fn existing_child(&self, _: &OsStr) -> io::Result<(Self, bool)> {
            unavailable()
        }
        pub fn child(&self, _: &OsStr) -> io::Result<Self> {
            unavailable()
        }
        pub fn create(&self, _: &OsStr) -> io::Result<File> {
            unavailable()
        }
        pub fn read(&self, _: &OsStr) -> io::Result<File> {
            unavailable()
        }
        pub fn move_to(&self, _: &OsStr, _: &Self, _: &OsStr) -> io::Result<()> {
            unavailable()
        }
        pub fn discard(&self, _: &OsStr, _: &File) -> io::Result<()> {
            unavailable()
        }
        pub fn entries(&self) -> io::Result<Vec<OsString>> {
            unavailable()
        }
        pub fn sync(&self) -> io::Result<()> {
            unavailable()
        }
    }
    pub fn read_only(_: &File) -> io::Result<bool> {
        unavailable()
    }
    pub fn same_file(_: &File, _: &File) -> io::Result<bool> {
        unavailable()
    }
    pub fn try_own(_: &File) -> io::Result<bool> {
        unavailable()
    }
}
#[cfg(not(unix))]
pub use other::{read_only, same_file, try_own};
