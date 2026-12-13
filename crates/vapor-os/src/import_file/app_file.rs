// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::io::{self, Read};
use std::path::Path;

/// Read a single local file into a bounded buffer for signature verification.
/// Keep these bytes for approval so a later path replacement cannot change the app.
#[cfg(not(windows))]
pub fn read_app_file(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    super::open_for_import(path, cap)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(windows)]
pub fn read_app_file(path: &Path, cap: u64) -> io::Result<Vec<u8>> {
    use std::fs::File;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Prefix};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x20_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    let refused = || io::Error::new(io::ErrorKind::InvalidInput, "Choose a local app file.");
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(refused());
    };
    if !matches!(prefix.kind(), Prefix::Disk(_)) || parts.next() != Some(Component::RootDir) {
        return Err(refused());
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(refused());
        };
        let name = name.to_string_lossy();
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if name.contains(':')
            || matches!(
                stem.as_str(),
                "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].into_iter().any(|prefix| {
                stem.strip_prefix(prefix).is_some_and(|n| {
                    matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³")
                })
            })
        {
            return Err(refused());
        }
    }
    // Hold each directory without delete sharing, walking from the drive
    // down. A parent cannot turn into a junction while the child is opened.
    let ancestors: Vec<_> = path.ancestors().skip(1).collect();
    let mut parents = Vec::new();
    for part in ancestors.into_iter().rev() {
        let directory = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(part)?;
        let meta = directory.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(refused());
        }
        parents.push(directory);
    }
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || meta.len() > cap
    {
        return Err(refused());
    }
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(refused());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_import_rejects_devices_streams_and_remote_paths() {
        for path in [
            r"file.json",
            r"C:\NUL.json",
            r"C:\COM1.json",
            r"C:\a:stream.json",
            r"\\.\COM1",
            r"\\host\share\file.json",
            r"\\?\C:\file.json",
        ] {
            assert_eq!(
                read_app_file(Path::new(path), 8192).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn app_file_reads_are_bounded_and_only_accept_regular_files() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("app-source-{}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let file = root.join("design.json");
        fs::write(&file, "hello").unwrap();
        assert_eq!(read_app_file(&file, 5).unwrap(), b"hello");
        assert!(read_app_file(&file, 4).is_err());
        assert!(read_app_file(&root, 5).is_err());
        #[cfg(unix)]
        {
            let link = root.join("link.json");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(read_app_file(&link, 5).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
