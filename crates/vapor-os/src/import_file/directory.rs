// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A read-only visit to a folder the person explicitly selected. Nodes are
//! minted only by enumerating an open directory. No descendant path is an input.

use std::{io, path::Path};

/// Both descriptor-relative walks and local caller ancestry are required.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

/// Give the visit worker its own descriptors. A stalled pipe must not hold
/// the process's stdout lock during shutdown or write a preview to a file.
pub fn viewer_pipes() -> io::Result<(std::fs::File, std::fs::File)> {
    #[cfg(unix)]
    {
        use std::{
            fs::File,
            os::{fd::AsFd, unix::fs::FileTypeExt},
        };
        let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        if input.metadata()?.file_type().is_fifo() && output.metadata()?.file_type().is_fifo() {
            return Ok((input, output));
        }
    }
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(unix, test))]
mod tests;
#[cfg(unix)]
pub use native::Entry;

#[cfg(unix)]
mod native {
    use super::*;
    use crate::import_file::FileVersion;
    use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
    use std::{
        fs::{File, Metadata},
        io::Read,
        os::unix::fs::MetadataExt,
        path::{Component, PathBuf},
        sync::Arc,
    };

    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::NOCTTY);
    const DIR: OFlags = READ.union(OFlags::DIRECTORY);
    const MAX_SCAN: usize = 128;
    const MAX_DEPTH: usize = 8;

    fn denied() -> io::Error {
        io::ErrorKind::PermissionDenied.into()
    }

    struct Root {
        path: PathBuf,
        pinned: File,
        version: FileVersion,
    }

    /// This value has no wire representation. Retain no open file descriptor
    /// for a descendant between requests.
    pub struct Entry {
        root: Arc<Root>,
        parts: Vec<(String, FileVersion)>,
    }

    fn check_owned(file: &File, meta: &Metadata) -> io::Result<()> {
        // SAFETY: geteuid takes no arguments and has no failure mode.
        if meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o022 != 0
            || !(meta.is_dir() || (meta.is_file() && meta.nlink() == 1))
        {
            return Err(denied());
        }
        #[cfg(target_vendor = "apple")]
        crate::import_file::refuse_alias_or_placeholder(file, meta)?;
        #[cfg(not(target_vendor = "apple"))]
        let _ = file;
        Ok(())
    }

    fn root_file(path: &Path) -> io::Result<File> {
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(denied());
        }
        let mut current = fs::open("/", DIR, Mode::empty())?;
        for part in path.components() {
            match part {
                Component::RootDir => {}
                Component::Normal(name) => {
                    current = fs::openat(current, name, DIR, Mode::empty())?;
                }
                _ => return Err(denied()),
            }
        }
        let file = File::from(current);
        check_owned(&file, &file.metadata()?)?;
        Ok(file)
    }

    fn child(dir: &File, name: &str, device: u64) -> io::Result<(File, FileVersion)> {
        let before = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let flags = match FileType::from_raw_mode(before.st_mode) {
            FileType::Directory => DIR,
            FileType::RegularFile if before.st_nlink == 1 => READ,
            _ => return Err(denied()),
        };
        let file = File::from(fs::openat(dir, name, flags, Mode::empty())?);
        let meta = file.metadata()?;
        if meta.dev() != device
            || before.st_dev as u64 != meta.dev()
            || before.st_ino != meta.ino()
            || meta.is_dir() != (flags == DIR)
        {
            return Err(denied());
        }
        check_owned(&file, &meta)?;
        Ok((file, FileVersion(meta)))
    }

    impl Entry {
        /// The caller explicitly selected the working directory. A rename
        /// between getcwd and the walk must not select its replacement.
        pub fn current() -> io::Result<Self> {
            let cwd = File::from(fs::open(".", DIR, Mode::empty())?);
            let root = Self::select(&std::env::current_dir()?)?;
            if FileVersion(cwd.metadata()?) != root.root.version {
                return Err(denied());
            }
            Ok(root)
        }

        pub fn select(path: &Path) -> io::Result<Self> {
            let pinned = root_file(path)?;
            Ok(Self {
                root: Arc::new(Root {
                    path: path.to_owned(),
                    version: FileVersion(pinned.metadata()?),
                    pinned,
                }),
                parts: Vec::new(),
            })
        }
        pub fn name(&self) -> Option<&str> {
            self.parts.last().map(|p| p.0.as_str())
        }
        fn metadata(&self) -> &Metadata {
            &self
                .parts
                .last()
                .map(|p| &p.1)
                .unwrap_or(&self.root.version)
                .0
        }
        pub fn is_folder(&self) -> bool {
            self.metadata().is_dir()
        }
        pub fn bytes(&self) -> u64 {
            self.metadata().len()
        }

        fn reopen(&self) -> io::Result<File> {
            let named = root_file(&self.root.path)?;
            if FileVersion(named.metadata()?) != self.root.version
                || FileVersion(self.root.pinned.metadata()?) != self.root.version
            {
                return Err(denied());
            }
            let mut file = self.root.pinned.try_clone()?;
            for (name, expected) in &self.parts {
                let (opened, actual) = child(&file, name, self.root.version.0.dev())?;
                if expected != &actual {
                    return Err(denied());
                }
                file = opened;
            }
            Ok(file)
        }

        pub fn check(&self) -> io::Result<()> {
            self.reopen().map(drop)
        }

        /// Check a native picker's optional device and inode assertion against
        /// the descriptor, using the exact canonical unsigned decimal spelling.
        pub fn matches_root(&self, expected: &std::ffi::OsStr) -> bool {
            self.parts.is_empty()
                && self.reopen().and_then(|f| f.metadata()).is_ok_and(|meta| {
                    expected == std::ffi::OsStr::new(&format!("{}:{}", meta.dev(), meta.ino()))
                })
        }

        /// Read only a fixed buffer matching the known size. Discard it on any error.
        pub fn read(&self, buf: &mut [u8]) -> io::Result<()> {
            if self.is_folder() || buf.len() as u64 != self.bytes() {
                return Err(denied());
            }
            let mut file = self.reopen()?;
            file.read_exact(buf)?;
            if file.read(&mut [0])? != 0
                || !crate::import_file::same_version(self.metadata(), &file.metadata()?)
            {
                return Err(denied());
            }
            self.check()
        }

        /// Count every directory entry against the scan budget, even when the
        /// caller may not see it. Return the visited prefix and a truncation bit.
        pub fn children(&self) -> io::Result<(Vec<Self>, bool)> {
            if !self.is_folder() {
                return Err(denied());
            }
            let here = self.reopen()?;
            let listing = Dir::new(fs::openat(&here, ".", DIR, Mode::empty())?)?;
            let mut result = Vec::new();
            let mut limited = false;
            let mut count = 0;
            for item in listing {
                let item = item?;
                let name = item.file_name();
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                if count == MAX_SCAN {
                    limited = true;
                    break;
                }
                count += 1;
                let Ok(name) = name.to_str() else { continue };
                if name.starts_with('.')
                    || name.len() > 255
                    || name.contains(['/', '\\'])
                    || name.chars().any(char::is_control)
                {
                    continue;
                }
                let Ok((_, version)) = child(&here, name, self.root.version.0.dev()) else {
                    continue;
                };
                if version.0.is_dir() && self.parts.len() + 1 >= MAX_DEPTH {
                    limited = true;
                    continue;
                }
                let mut parts = self.parts.clone();
                parts.push((name.to_owned(), version));
                result.push(Self {
                    root: self.root.clone(),
                    parts,
                });
            }
            self.check()?;
            Ok((result, limited))
        }
    }
}

#[cfg(not(unix))]
pub struct Entry(());

#[cfg(not(unix))]
impl Entry {
    pub fn current() -> io::Result<Self> {
        Err(crate::unsupported("read-only folder previews"))
    }
    pub fn select(_: &Path) -> io::Result<Self> {
        Err(crate::unsupported("read-only folder previews"))
    }
    pub fn name(&self) -> Option<&str> {
        None
    }
    pub fn is_folder(&self) -> bool {
        false
    }
    pub fn bytes(&self) -> u64 {
        0
    }
    pub fn check(&self) -> io::Result<()> {
        Err(crate::unsupported("read-only folder previews"))
    }
    pub fn matches_root(&self, _: &std::ffi::OsStr) -> bool {
        false
    }
    pub fn read(&self, _: &mut [u8]) -> io::Result<()> {
        Err(crate::unsupported("read-only folder previews"))
    }
    pub fn children(&self) -> io::Result<(Vec<Self>, bool)> {
        Err(crate::unsupported("read-only folder previews"))
    }
}
