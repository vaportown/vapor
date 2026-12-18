// Copyright (c) 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Bind local paths one component at a time. The private ACL and path checks
//! come from the Windows Trail reader. See windows/security.rs for the MIT license.

pub(crate) mod security;
#[cfg(test)]
mod tests;

use super::Create;
use std::fs::{self, File};
use std::io;
use std::mem::size_of_val;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Storage::FileSystem::*;

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Vapor requires a regular local path without links",
    )
}

fn local_path(path: &Path) -> io::Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
            return Err(refused());
        }
        std::env::current_dir()?.join(path)
    };
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(refused());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(refused());
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(refused());
    }
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: The drive name is a terminated UTF-16 root, never a network path.
    if unsafe { GetDriveTypeW(drive.as_ptr()) }
        != windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED
    {
        return Err(refused());
    }
    // Normalize ordinary mixed separators before using an extended-length
    // path. Never add a verbatim prefix to the original unchecked spelling.
    let mut normalized = PathBuf::from(format!(r"\\?\{}:\", char::from(letter)));
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(refused());
        };
        let name = name.to_str().ok_or_else(refused)?;
        let base = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device = base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"));
        if name.ends_with(['.', ' '])
            || name.contains([':', '/', '\\', '\0'])
            || matches!(
                base.as_str(),
                "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || device.is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        {
            return Err(refused());
        }
        normalized.push(name);
    }
    Ok(normalized)
}

/// Open one component only after its parent is pinned. Classify the handle,
/// never the target of a name that might be a junction or another reparse point.
/// Windows applies share modes only between handles that hold a data, execute or
/// delete right, so ask to traverse. An attribute-only handle would not stop a rename.
fn component(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let entry = File::options()
        .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    let metadata = entry.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused());
    }
    Ok((entry, metadata))
}

fn directory(path: &Path) -> io::Result<File> {
    let (dir, metadata) = component(path)?;
    metadata.is_dir().then_some(dir).ok_or_else(refused)
}

/// Hold each ancestor without delete sharing. Never follow a junction while
/// stepping to the next component or creating a missing private directory.
fn directories(path: &Path, create: bool) -> io::Result<Vec<File>> {
    let path = local_path(path)?;
    let mut held = Vec::new();
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        let handle = match directory(&current) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                security::create_directory(&current).or_else(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })?;
                directory(&current)?
            }
            result => result?,
        };
        held.push(handle);
    }
    Ok(held)
}

fn parents(path: &Path, create: bool) -> io::Result<Vec<File>> {
    let path = local_path(path)?;
    directories(path.parent().ok_or_else(refused)?, create)
}

/// Keep the private directory and every parent fixed while a caller opens
/// related files by name. No existing folder has its security changed.
pub fn hold_private_dir(path: &Path, create: bool) -> io::Result<Vec<File>> {
    let held = directories(path, create)?;
    security::private(held.last().ok_or_else(refused)?, true)?;
    Ok(held)
}

pub(super) fn create_dir(path: &Path, recursive: bool) -> io::Result<()> {
    if recursive {
        hold_private_dir(path, true)?;
    } else {
        let path = local_path(path)?;
        let _held = parents(&path, false)?;
        security::create_directory(&path)?;
        security::private(&directory(&path)?, true)?;
    }
    Ok(())
}

fn regular(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(refused());
    }
    Ok(())
}

/// A credential cannot have another name, including a link outside the
/// private folder. Verify the open handle before exposing or writing bytes.
pub(super) fn owned_private_regular(file: &File) -> io::Result<bool> {
    if regular(file).is_err() {
        return Ok(false);
    }
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: The descriptor belongs to file. The output buffer and byte
    // count correspond to FileStandardInfo and are live through the call.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if info.NumberOfLinks != 1 || info.DeletePending || info.Directory {
        return Ok(false);
    }
    match security::private(file, false) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(false),
        Err(e) => Err(e),
    }
}

fn existing(path: &Path, access: u32) -> io::Result<File> {
    File::options()
        .access_mode(access)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}

pub(super) fn open(path: &Path, how: Create) -> io::Result<File> {
    let path = local_path(path)?;
    let _held = parents(&path, false)?;
    let access = FILE_READ_ATTRIBUTES
        | READ_CONTROL
        | SYNCHRONIZE
        | match how {
            Create::OpenOrCreate => FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            Create::New => FILE_GENERIC_WRITE,
            Create::Append => FILE_APPEND_DATA,
        };
    // CREATE_NEW can never follow a link or truncate an existing name.
    // Check an existing file through its non-following handle, including
    // when another opener created it between directory and file checks.
    let file = match security::create_file(&path, access) {
        Err(e) if how != Create::New && e.kind() == io::ErrorKind::AlreadyExists => {
            existing(&path, access)?
        }
        result => result?,
    };
    if !owned_private_regular(&file)? {
        return Err(refused());
    }
    Ok(file)
}

pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let path = local_path(path)?;
    let _held = parents(&path, false)?;
    let file = existing(&path, FILE_GENERIC_READ)?;
    regular(&file)?;
    Ok(file)
}

pub(super) fn open_regular_below(root: &Path, relative: &Path) -> io::Result<File> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    open_regular(&root.join(relative))
}
