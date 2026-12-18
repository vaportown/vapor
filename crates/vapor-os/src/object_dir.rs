// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Descriptor-relative operations for Vapor's private object store.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
pub struct ObjectDir(File);

// The unsupported implementation cannot return a directory handle.
#[cfg(not(unix))]
pub enum ObjectDir {}

#[cfg(unix)]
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
        /// Publish a staged archive or recovery directory beside its final name.
        /// The parent can be a user's export directory. Do not change its mode.
        pub fn publish_sibling(parent: &Path, staged: &OsStr, target: &OsStr) -> io::Result<()> {
            let dir = Self(File::from(fs::open(parent, DIR, Mode::empty())?));
            dir.move_to(staged, &dir, target)?;
            dir.sync()
        }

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
        /// Opens an existing store folder without creating directories, repairing modes, or syncing.
        /// Returns `Ok(None)` when `data` or `store` is missing or `store` is not mode `0700`.
        pub fn open_existing(data: &Path, store: &str) -> io::Result<Option<Self>> {
            let fd = match fs::open(data, DIR, Mode::empty()) {
                Ok(fd) => fd,
                Err(Errno::NOENT) => return Ok(None),
                Err(err) => return Err(err.into()),
            };
            Self(File::from(fd)).child_existing(store.as_ref())
        }
        pub fn child(&self, name: &OsStr) -> io::Result<Self> {
            let name = one(name)?;
            match fs::mkdirat(&self.0, name, PRIVATE_DIR) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(err) => return Err(err.into()),
            }
            let (dir, repaired) = self.existing_child(name)?;
            if repaired {
                dir.sync()?;
            }
            self.sync()?;
            Ok(dir)
        }
        /// Opens an existing `0700` child folder without creating, repairing, or syncing.
        pub fn child_existing(&self, name: &OsStr) -> io::Result<Option<Self>> {
            let fd = match fs::openat(&self.0, one(name)?, DIR, Mode::empty()) {
                Ok(fd) => fd,
                Err(Errno::NOENT) => return Ok(None),
                Err(err) => return Err(err.into()),
            };
            let file = File::from(fd);
            owner(&file)?;
            if file.metadata()?.mode() & 0o7777 != 0o700 {
                return Ok(None);
            }
            Ok(Some(Self(file)))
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
    pub fn is_read_only(file: &File) -> io::Result<bool> {
        owner(file)?;
        let m = file.metadata()?;
        if !m.is_file() || m.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid store file",
            ));
        }
        Ok(m.mode() & 0o7777 == 0o400)
    }
    pub fn read_only(file: &File) -> io::Result<bool> {
        if is_read_only(file)? {
            return Ok(false);
        }
        fs::fchmod(file, Mode::RUSR)?;
        Ok(true)
    }
}

#[cfg(unix)]
pub use native::{is_read_only, read_only, same_file, try_own};

#[cfg(not(unix))]
mod other {
    use super::*;
    fn unavailable<T>() -> io::Result<T> {
        Err(crate::unsupported("private file storage"))
    }
    impl ObjectDir {
        pub fn publish_sibling(_: &Path, _: &OsStr, _: &OsStr) -> io::Result<()> {
            unavailable()
        }
        pub fn open(_: &Path, _: &str) -> io::Result<Self> {
            unavailable()
        }
        pub fn open_existing(_: &Path, _: &str) -> io::Result<Option<Self>> {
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
        pub fn child_existing(&self, _: &OsStr) -> io::Result<Option<Self>> {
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
    pub fn is_read_only(_: &File) -> io::Result<bool> {
        unavailable()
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
pub use other::{is_read_only, read_only, same_file, try_own};

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn temp(label: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "vapor-os-object-dir-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        Temp(dir)
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn publishing_a_quarantine_cannot_replace_even_an_empty_directory() {
        let temp = temp("publish");
        let parent = &temp.0;
        let before = mode(parent);
        std::fs::create_dir(parent.join("staged")).unwrap();
        std::fs::create_dir(parent.join("empty")).unwrap();
        let publish = |to: &str| ObjectDir::publish_sibling(parent, "staged".as_ref(), to.as_ref());
        assert!(publish("empty").is_err());
        assert!(publish("../other").is_err());
        assert!(parent.join("staged").is_dir());
        publish("new").unwrap();
        assert!(parent.join("new").is_dir());
        assert_eq!(before, mode(parent));
    }

    #[test]
    fn open_existing_and_child_existing_require_ready_private_directories_without_mutating() {
        let tmp = temp("existing");
        let data = tmp.0.join("data");

        // Missing data root or store subtree returns Ok(None) without creating anything.
        assert!(ObjectDir::open_existing(&data, "files").unwrap().is_none());
        assert!(!data.exists());
        std::fs::create_dir(&data).unwrap();
        assert!(ObjectDir::open_existing(&data, "files").unwrap().is_none());
        assert!(!data.join("files").exists());

        // Initialized 0700 store and child succeed on the read-only path.
        let files = ObjectDir::open(&data, "files").unwrap();
        files.child("delivery".as_ref()).unwrap();
        let reopened = ObjectDir::open_existing(&data, "files")
            .unwrap()
            .expect("0700 store exists");
        assert!(
            reopened
                .child_existing("delivery".as_ref())
                .unwrap()
                .is_some()
        );
        assert!(
            reopened
                .child_existing("missing".as_ref())
                .unwrap()
                .is_none()
        );

        // Non-0700 modes return Ok(None) without mutating permissions; child/open repair and sync.
        let delivery_path = data.join("files/delivery");
        std::fs::set_permissions(&delivery_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            reopened
                .child_existing("delivery".as_ref())
                .unwrap()
                .is_none()
        );
        assert_eq!(mode(&delivery_path), 0o755);
        reopened.child("delivery".as_ref()).unwrap();
        assert_eq!(mode(&delivery_path), 0o700);

        let files_path = data.join("files");
        std::fs::set_permissions(&files_path, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(ObjectDir::open_existing(&data, "files").unwrap().is_none());
        assert_eq!(mode(&files_path), 0o750);
        ObjectDir::open(&data, "files").unwrap();
        assert_eq!(mode(&files_path), 0o700);

        // Symlinks and non-directory entries fail closed with Err rather than Ok(None).
        let target = tmp.0.join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, files_path.join("link")).unwrap();
        assert!(reopened.child_existing("link".as_ref()).is_err());

        std::fs::write(files_path.join("regular"), b"x").unwrap();
        assert!(reopened.child_existing("regular".as_ref()).is_err());

        let data_link = tmp.0.join("data-link");
        std::os::unix::fs::symlink(&data, &data_link).unwrap();
        assert!(ObjectDir::open_existing(&data_link, "files").is_err());

        // is_read_only observes non-0400 files without mutating; read_only repairs to 0400.
        let created = reopened.create("binding".as_ref()).unwrap();
        assert!(!is_read_only(&created).unwrap());
        assert_eq!(mode(&files_path.join("binding")), 0o600);
        assert!(read_only(&created).unwrap());
        assert_eq!(mode(&files_path.join("binding")), 0o400);
        assert!(is_read_only(&created).unwrap());
        assert!(!read_only(&created).unwrap());
    }
}
