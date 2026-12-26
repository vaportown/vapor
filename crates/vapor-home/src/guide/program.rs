// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where the macOS floating setup guide helper comes from. Vapor carries it inside itself and
//! writes it into its private folder on first use, matching the packaging of `vapor-voice`.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use vapor_os::{paths, private_file};

/// Empty in a build without it. `build.rs` puts it there. The linker keeps it even while nothing
/// starts it, so that a release can always compare the bytes.
#[used]
static PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vapor-guide"));

/// Whether the floating guide helper can run on this machine.
pub(super) fn available() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let remote = set("SSH_CONNECTION") || set("SSH_TTY");
    is_local_mac(std::env::consts::OS, remote) && !PROGRAM.is_empty()
}

pub(super) fn is_local_mac(system: &str, remote: bool) -> bool {
    system == "macos" && !remote
}

/// Builds a command for the floating guide helper, writing it atomically into Vapor's private
/// state folder first.
pub(super) fn command(topic: &str) -> Result<Command, String> {
    if !available() {
        return Err("The floating guide is available in macOS releases of Vapor.".into());
    }
    let path = folder()
        .ok_or_else(|| io::Error::other("no private folder"))
        .and_then(|folder| embedded(&folder))
        .map_err(|e| format!("Vapor couldn't write the setup guide helper: {e}."))?;
    let mut command = Command::new(path);
    // Vapor's environment can hold secrets, and this helper needs none of them.
    command.env_clear();
    command.args(["--topic", topic]);
    Ok(command)
}

pub(super) fn embedded(folder: &Path) -> io::Result<PathBuf> {
    place(folder, &crate::helper::unpack("vapor-guide", PROGRAM)?)
}

fn folder() -> Option<PathBuf> {
    paths::state_dir().map(|state| state.join("guide"))
}

/// Puts `program` into `folder`, unless the exact bytes are already there.
pub(super) fn place(folder: &Path, program: &[u8]) -> io::Result<PathBuf> {
    let path = folder.join("vapor-guide");
    let mut there = Vec::new();
    let read = private_file::open_regular(&path).and_then(|mut f| f.read_to_end(&mut there));
    if read.is_ok() && there == program {
        return Ok(path);
    }
    private_file::create_dir(folder, true)?;
    let mut mode = private_file::directory_permissions()?;
    mode.set_readonly(true);
    let mut new = tempfile::Builder::new()
        .permissions(mode)
        .tempfile_in(folder)?;
    new.write_all(program)?;
    new.persist(&path)?;
    Ok(path)
}

/// Removes the extracted helper binary when Vapor is uninstalled.
pub fn remove() -> io::Result<()> {
    folder().map_or(Ok(()), |folder| take_away(&folder))
}

fn take_away(folder: &Path) -> io::Result<()> {
    match fs::remove_file(folder.join("vapor-guide")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let _ = fs::remove_dir(folder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_mac_sessions_can_show_the_floating_guide() {
        assert!(is_local_mac("macos", false));
        assert!(!is_local_mac("macos", true));
        assert!(!is_local_mac("linux", false));
        assert!(!is_local_mac("linux", true));
    }

    #[test]
    fn the_helper_is_private_and_updates_atomically() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("state/guide");
        let path = place(&folder, b"one").unwrap();
        let about = fs::metadata(&path).unwrap();
        assert_eq!(private_file::is_private(&about), Some(true));
        assert!(about.permissions().readonly());
        assert_eq!(fs::read(&path).unwrap(), b"one");

        place(&folder, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn uninstall_removes_only_vapor_guide() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("guide");
        take_away(&folder).unwrap();
        let path = place(&folder, b"one").unwrap();
        let note = folder.join("keep.txt");
        fs::write(&note, b"mine").unwrap();
        take_away(&folder).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(&note).unwrap(), b"mine");

        fs::remove_file(&note).unwrap();
        place(&folder, b"one").unwrap();
        take_away(&folder).unwrap();
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_helper_path_is_replaced_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("other");
        fs::write(&target, b"original").unwrap();
        std::os::unix::fs::symlink(&target, home.path().join("vapor-guide")).unwrap();
        let path = place(home.path(), b"replacement").unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(fs::read(&target).unwrap(), b"original");
    }

    #[cfg(guide_inside)]
    #[test]
    fn embedded_guide_helper_passes_self_test() {
        let home = tempfile::tempdir().unwrap();
        let path = embedded(home.path()).unwrap();
        let out = Command::new(path)
            .env_clear()
            .arg("--self-test")
            .output()
            .expect("vapor-guide runs");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            r#"{"is":"ok"}"#
        );
    }
}
