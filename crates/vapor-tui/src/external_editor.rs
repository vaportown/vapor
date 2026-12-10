// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;

use vapor_os::{import_file::open_for_import, private_file};

// spec[impl compose.terminal.external]
pub(crate) fn edit(body: &str) -> io::Result<String> {
    let command = ["VISUAL", "EDITOR"]
        .into_iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .ok_or_else(|| {
            io::Error::other("Set VISUAL or EDITOR to edit the draft in a terminal editor.")
        })?;
    let state = vapor_os::paths::state_dir()
        .ok_or_else(|| io::Error::other("The Vapor state folder is unavailable."))?;
    edit_in(&state, &command, body)
}

fn edit_in(state: &Path, command: &str, body: &str) -> io::Result<String> {
    let argv = shell_words::split(command).map_err(io::Error::other)?;
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("The editor command is empty."))?;
    let folder = state.join("composer");
    private_file::create_dir(&folder, true)?;
    if private_file::is_private(&folder.metadata()?) != Some(true) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The composer folder must be private.",
        ));
    }
    // Some editors save backups alongside the draft. Give this invocation its
    // own directory so that both success and cancellation clean up its copies.
    let editing = tempfile::Builder::new()
        .prefix("edit-")
        .tempdir_in(&folder)?;
    let mut path = tempfile::Builder::new()
        .prefix("draft-")
        .suffix(".md")
        .tempfile_in(editing.path())?;
    path.write_all(body.as_bytes())?;
    path.as_file().sync_all()?;
    // Close the original descriptor. Editors can save by renaming a new file over the old one.
    let path = path.into_temp_path();
    let status = Command::new(program).args(args).arg(&*path).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("Editor exited with {status}.")));
    }
    let mut edited = String::new();
    open_for_import(&path, super::compose::MAX_BODY_BYTES as u64)?.read_to_string(&mut edited)?;
    Ok(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // spec[verify compose.terminal.external]
    fn a_successful_atomic_save_is_read_back_and_the_private_temp_file_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let command = r#"sh -c '
            set -eu
            mode=$(LC_ALL=C ls -ld "$1" | cut -c1-10)
            test "$mode" = "-rw-------"
            cp "$1" "$1~"
            printf edited > "$1.new"
            mv "$1.new" "$1"
        ' editor"#;
        assert_eq!(edit_in(&dir, command, "original").unwrap(), "edited");
        assert_eq!(
            std::fs::read_dir(temp.path().join("composer"))
                .unwrap()
                .count(),
            0
        );
        assert!(edit_in(&dir, r#"sh -c 'cp "$1" "$1~"; exit 1' editor"#, "original").is_err());
        assert_eq!(
            std::fs::read_dir(temp.path().join("composer"))
                .unwrap()
                .count(),
            0
        );
    }
}
