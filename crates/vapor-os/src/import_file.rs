// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Open one local file chosen for import. The caller stages its bytes and publishes
//! them only after the descriptor still identifies the same, complete file.

use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

mod app_file;
pub mod directory;
pub use app_file::read_app_file;

#[derive(Debug)]
pub struct ImportFile {
    file: File,
    before: Metadata,
    path: PathBuf,
    read_bytes: u64,
    checked_end: bool,
}

/// Identity, size and change timestamps from a regular file opened without links.
#[derive(Clone, Debug)]
pub struct FileVersion(Metadata);

impl PartialEq for FileVersion {
    fn eq(&self, other: &Self) -> bool {
        same_version(&self.0, &other.0)
    }
}

/// Observe an admitted local file without reading its contents.
pub fn file_version(path: &Path, cap: u64) -> io::Result<FileVersion> {
    open_for_import(path, cap).map(|source| FileVersion(source.before))
}

impl ImportFile {
    /// Verify the writer's descriptor identity before consuming any bytes.
    #[cfg(feature = "local-reply")]
    pub(crate) fn private_version(&self, file: (u64, u64)) -> Option<FileVersion> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if self.before.nlink() != 1 {
                return None;
            }
        }
        (crate::private_file::file_identity(&self.before)? == file
            && crate::private_file::owned_private_regular(&self.file).ok()?)
        .then(|| FileVersion(self.before.clone()))
    }

    /// The source's size at admission. A successful copy writes exactly this many bytes.
    pub fn byte_len(&self) -> u64 {
        self.before.len()
    }

    /// On error the destination may have received bytes and must be discarded.
    pub fn write_to(mut self, mut staged: impl Write) -> io::Result<()> {
        io::copy(&mut self, &mut staged)?;
        Ok(())
    }
}

impl Read for ImportFile {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if dest.is_empty() || self.checked_end {
            return Ok(0);
        }
        let left = self.byte_len() - self.read_bytes;
        if left != 0 {
            let take = left.min(dest.len() as u64) as usize;
            let n = self.file.read(&mut dest[..take])?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "file changed while reading",
                ));
            }
            self.read_bytes += n as u64;
            return Ok(n);
        }
        if self.file.read(&mut [0])? != 0
            || !same_version(&self.before, &self.file.metadata()?)
            || !same_version(&self.before, &open_without_links(&self.path)?.metadata()?)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file changed while reading",
            ));
        }
        self.checked_end = true;
        Ok(0)
    }
}

#[cfg(unix)]
fn same_version(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

#[cfg(not(unix))]
fn same_version(_: &Metadata, _: &Metadata) -> bool {
    false
}

/// Open exactly one regular file. The cap is checked before any content is copied.
#[cfg(unix)]
// spec[impl files.ingest.regular-only]
pub fn open_for_import(path: &Path, cap: u64) -> io::Result<ImportFile> {
    let file = open_without_links(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose one regular file",
        ));
    }
    #[cfg(target_vendor = "apple")]
    refuse_alias_or_placeholder(&file, &before)?;
    if before.len() > cap {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "file is {} bytes, above the import limit of {cap} bytes",
                before.len()
            ),
        ));
    }
    Ok(ImportFile {
        file,
        before,
        path: path.to_owned(),
        read_bytes: 0,
        checked_end: false,
    })
}

#[cfg(not(unix))]
pub fn open_for_import(_: &Path, _: u64) -> io::Result<ImportFile> {
    Err(crate::unsupported("local file import"))
}

#[cfg(not(unix))]
fn open_without_links(_: &Path) -> io::Result<File> {
    Err(crate::unsupported("local file import"))
}

#[cfg(target_vendor = "apple")]
fn open_without_links(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

#[cfg(target_vendor = "apple")]
fn refuse_alias_or_placeholder(file: &File, metadata: &Metadata) -> io::Result<()> {
    use rustix::io::Errno;
    use std::os::darwin::fs::MetadataExt;
    // sys/stat.h SF_DATALESS and the Finder fileInfo kIsAlias flag.
    const DATALESS: u32 = 0x4000_0000;
    let mut info = [0u8; 32];
    match rustix::fs::fgetxattr(file, "com.apple.FinderInfo", &mut info[..]) {
        Ok(32) if info[8] & 0x80 == 0 && metadata.st_flags() & DATALESS == 0 => Ok(()),
        Err(Errno::NOATTR | Errno::NOTSUP) if metadata.st_flags() & DATALESS == 0 => Ok(()),
        Err(err) if !matches!(err, Errno::NOATTR | Errno::NOTSUP) => Err(err.into()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose a local file with its own bytes",
        )),
    }
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn open_without_links(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let start = if path.is_absolute() { "/" } else { "." };
    let mut parent = open(start, flags | OFlags::DIRECTORY, Mode::empty())?;
    let bytes = path.as_os_str().as_bytes();
    // Walk descriptors so replacing a parent with a symlink cannot redirect the read.
    let mut parts = bytes.split(|&b| b == b'/').peekable();
    while let Some(part) = parts.next() {
        let name = OsStr::from_bytes(part);
        if parts.peek().is_none() {
            return Ok(File::from(openat(parent, name, flags, Mode::empty())?));
        }
        if !part.is_empty() {
            parent = openat(parent, name, flags | OFlags::DIRECTORY, Mode::empty())?;
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, "choose a file"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let parent = fs::canonicalize(std::env::temp_dir()).unwrap();
            let path = parent.join(format!(
                "vapor-import-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn a_replaced_or_linked_path_cannot_reuse_a_file_version() {
        let dir = Folder::new();
        let path = dir.0.join("source");
        fs::write(&path, b"one").unwrap();
        let original = file_version(&path, 3).unwrap();
        assert_eq!(file_version(&path, 3).unwrap(), original);
        assert!(file_version(&path, 2).is_err());
        let replacement = dir.0.join("another");
        fs::write(&replacement, b"two").unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_ne!(file_version(&path, 3).unwrap(), original);
        let link = dir.0.join("link");
        symlink(&path, &link).unwrap();
        assert!(file_version(&link, 3).is_err());
        fs::remove_file(&path).unwrap();
        assert!(file_version(&path, 3).is_err());
    }

    #[test]
    fn only_a_complete_unchanged_file_is_accepted() {
        let dir = Folder::new();
        let path = dir.0.join("fixture");
        fs::write(&path, b"abc").unwrap();
        let err = open_for_import(&path, 2).unwrap_err();
        assert!(err.to_string().contains("3 bytes"), "{err:?}");
        assert!(err.to_string().contains("2 bytes"));
        let source = open_for_import(&path, 3).unwrap();
        assert_eq!(source.byte_len(), 3);
        let mut bytes = Vec::new();
        source.write_to(&mut bytes).unwrap();
        assert_eq!(bytes, b"abc");

        for replacement in [b"x".as_slice(), b"abcd", b"xyz"] {
            fs::write(&path, b"abc").unwrap();
            let source = open_for_import(&path, 3).unwrap();
            if replacement.len() == 3 {
                // Replacement through rename is refused even when metadata lengths match.
                let new = dir.0.join("replacement");
                fs::write(&new, replacement).unwrap();
                fs::rename(new, &path).unwrap();
            } else {
                fs::write(&path, replacement).unwrap();
            }
            assert!(source.write_to(io::sink()).is_err());
        }
        fs::write(&path, []).unwrap();
        open_for_import(&path, 0)
            .unwrap()
            .write_to(io::sink())
            .unwrap();
    }

    #[test]
    // spec[verify files.ingest.regular-only]
    fn refuses_links_folders_and_devices_before_copying() {
        let dir = Folder::new();
        let p = &dir.0;
        fs::write(p.join("regular"), b"one file").unwrap();
        symlink("regular", p.join("link")).unwrap();
        symlink(".", p.join("parent-link")).unwrap();
        for path in [
            p.clone(),
            p.join("link"),
            p.join("parent-link/regular"),
            PathBuf::from("/dev/zero"),
        ] {
            assert!(open_for_import(&path, 10).is_err(), "{}", path.display());
        }
        use std::os::unix::ffi::OsStrExt;
        let pipe = std::ffi::CString::new(p.join("pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: pipe is a live, NUL-terminated path inside this test's directory.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert!(open_for_import(&p.join("pipe"), 10).is_err());
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn refuses_finder_aliases_with_regular_file_bytes() {
        let dir = Folder::new();
        let path = dir.0.join("alias");
        fs::write(&path, b"alias metadata").unwrap();
        let f = File::open(&path).unwrap();
        let mut info = [0u8; 32];
        info[8] = 0x80;
        rustix::fs::fsetxattr(
            f,
            "com.apple.FinderInfo",
            &info,
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        assert!(open_for_import(&path, 1024).is_err());
    }
}
