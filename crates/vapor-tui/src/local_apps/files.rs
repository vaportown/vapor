// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, PathBuf, Prefix},
};

use tempfile::NamedTempFile;
use vapor_proto::portable_app::MAX_APP_BYTES;

// The person types a local JSON path. No imported label, app id, or shell
// expression is a file name. Do not accept device paths or alternate streams.
fn local_path(input: &str) -> Result<PathBuf, String> {
    let path = std::path::absolute(input).map_err(|_| "Enter a local file path.")?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        || path.components().any(|part| match part {
            Component::Prefix(prefix) => !matches!(prefix.kind(), Prefix::Disk(_)),
            Component::Normal(name) => name.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return Err("Choose a local file ending in .json.".into());
    }
    Ok(path)
}

pub(super) fn read(input: &str) -> Result<String, String> {
    let path = local_path(input)?;
    let bytes = vapor_os::import_file::read_app_file(&path, MAX_APP_BYTES as u64)
        .map_err(|_| "Choose a local app file up to 8 KiB, without links.")?;
    String::from_utf8(bytes).map_err(|_| "Choose a signed Vapor app file.".into())
}

pub(super) struct Destination {
    path: PathBuf,
    staging: NamedTempFile,
}

const EXISTS: &str = "File exists. Choose a new name.";

impl Destination {
    // Check the destination before publishing. The final no-clobber operation
    // also protects a file created while the person signs the release.
    pub fn new(input: &str) -> Result<Self, String> {
        let path = local_path(input)?;
        match fs::symlink_metadata(&path) {
            Ok(_) => return Err(EXISTS.into()),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err("Choose a different file path.".into()),
        }
        let parent = path.parent().ok_or("Enter a file path.")?;
        let staging = NamedTempFile::new_in(parent).map_err(|_| "Choose a writable folder.")?;
        Ok(Self { path, staging })
    }

    pub fn save(mut self, file: &str) -> Result<(), String> {
        self.staging
            .write_all(file.as_bytes())
            .and_then(|()| self.staging.as_file().sync_all())
            .map_err(|_| "Could not save the file. Choose a different folder.")?;
        self.staging
            .persist_noclobber(&self.path)
            .map_err(|error| {
                if error.error.kind() == ErrorKind::AlreadyExists {
                    EXISTS
                } else {
                    "Could not save the file. Choose a new path."
                }
            })?;
        Ok(())
    }
}
