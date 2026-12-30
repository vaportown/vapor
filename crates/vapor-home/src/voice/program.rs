// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Where the program that listens comes from. Vapor carries it inside itself and writes it into
//! its private folder at the first F2, so nothing has to be installed or downloaded for it.
//!
//! Apple's linker signs it for this Mac. A release adds Vapor's Developer ID after the build, with
//! this program already inside. That signature is for launchd, which never starts this one.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use vapor_os::{host, paths, private_file};

/// Empty in a build without it. `build.rs` puts it there. The linker keeps it even while nothing
/// starts it, so that a release can always compare the bytes.
#[used]
static PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vapor-voice"));

/// Why nothing can listen here, in one sentence, or nothing when it can. It is quick enough to
/// ask at each drawing.
pub(super) fn why_not() -> Option<String> {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let remote = set("SSH_CONNECTION") || set("SSH_TTY");
    let version = host::os_version().unwrap_or_default();
    deaf(std::env::consts::OS, &version, remote).or_else(|| {
        let without = "This build of Vapor has no voice. The released one has it.";
        PROGRAM.is_empty().then(|| without.into())
    })
}

/// What starts the program, or one sentence that says why it can't.
pub(super) fn command() -> Result<Command, String> {
    if let Some(why) = why_not() {
        return Err(why);
    }
    let path = folder()
        .ok_or_else(|| io::Error::other("no private folder"))
        .and_then(|folder| embedded(&folder))
        .map_err(|e| format!("Vapor couldn't write the program that listens: {e}."))?;
    let mut command = Command::new(path);
    // Vapor's environment can hold keys, and this program needs none of it.
    command.env_clear();
    Ok(command)
}

/// Why nobody is heard on this computer, or nothing when somebody can be.
fn deaf(system: &str, version: &str, remote: bool) -> Option<String> {
    let major = version.split('.').next().and_then(|v| v.parse().ok());
    if remote {
        // Its microphone would be in another room.
        let here = "Vapor runs on another computer, which can't hear you.";
        return Some(format!(
            "{here} Use the dictation of the device in front of you."
        ));
    }
    match (system, major) {
        ("macos", Some(26..)) => None,
        ("macos", _) => Some(format!(
            "Voice needs macOS 26 or later, and this Mac has {version}."
        )),
        _ => Some("Voice needs a Mac with macOS 26 or later.".into()),
    }
}

pub(super) fn embedded(folder: &Path) -> io::Result<PathBuf> {
    place(folder, &crate::helper::unpack("vapor-voice", PROGRAM)?)
}

fn folder() -> Option<PathBuf> {
    paths::state_dir().map(|state| state.join("voice"))
}

/// Puts `program` into `folder`, unless it lies there already. The old one of another version
/// goes away, and one that runs keeps running.
pub(super) fn place(folder: &Path, program: &[u8]) -> io::Result<PathBuf> {
    let path = folder.join("vapor-voice");
    let mut there = Vec::new();
    let read = private_file::open_regular(&path).and_then(|mut f| f.read_to_end(&mut there));
    if read.is_ok() && there == program {
        return Ok(path);
    }
    private_file::create_dir(folder, true)?;
    // Everybody else gets nothing, and nobody writes.
    let mut mode = private_file::directory_permissions()?;
    mode.set_readonly(true);
    let mut new = tempfile::Builder::new()
        .permissions(mode)
        .tempfile_in(folder)?;
    new.write_all(program)?;
    new.persist(&path)?;
    Ok(path)
}

/// Takes the program away again when Vapor leaves this computer.
pub fn remove() -> io::Result<()> {
    folder().map_or(Ok(()), |folder| take_away(&folder))
}

/// Everything else in `folder` belongs to somebody else and stays.
fn take_away(folder: &Path) -> io::Result<()> {
    match fs::remove_file(folder.join("vapor-voice")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    // This works only when the folder is empty.
    let _ = fs::remove_dir(folder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_computer_that_cannot_listen_says_so_in_one_sentence() {
        assert_eq!(deaf("macos", "26.0", false), None);
        assert_eq!(deaf("macos", "27.2.1", false), None);
        let old = deaf("macos", "15.7.3", false).unwrap();
        assert_eq!(
            old,
            "Voice needs macOS 26 or later, and this Mac has 15.7.3."
        );
        let linux = deaf("linux", "6.8.0-49-generic", false).unwrap();
        assert_eq!(linux, "Voice needs a Mac with macOS 26 or later.");
        // Also when that computer is a Mac that could.
        assert!(
            deaf("macos", "26.0", true)
                .unwrap()
                .contains("another computer")
        );
        assert!(
            deaf("linux", "", true)
                .unwrap()
                .contains("another computer")
        );
    }

    #[test]
    fn the_program_is_private_and_a_changed_one_is_written_again() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("state/voice");
        let path = place(&folder, b"one").unwrap();
        let written = |path: &Path| {
            let about = fs::metadata(path).unwrap();
            assert_eq!(private_file::is_private(&about), Some(true));
            assert!(about.permissions().readonly());
            (fs::read(path).unwrap(), private_file::file_identity(&about))
        };
        let first = written(&path);
        assert_eq!(first.0, b"one");
        place(&folder, b"one").unwrap();
        assert_eq!(written(&path), first, "the same file");

        // An update brings another program, and a broken disk brings a part of one.
        place(&folder, b"two").unwrap();
        assert_eq!(written(&path).0, b"two");
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"tw").unwrap();
        place(&folder, b"two").unwrap();
        assert_eq!(written(&path).0, b"two");
        assert_eq!(
            fs::read_dir(&folder).unwrap().count(),
            1,
            "nothing else stays"
        );
    }

    #[test]
    fn only_the_program_goes_away_with_vapor() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("voice");
        take_away(&folder).unwrap();
        let path = place(&folder, b"one").unwrap();
        let own = folder.join("notes.txt");
        fs::write(&own, b"mine").unwrap();
        take_away(&folder).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(&own).unwrap(), b"mine");

        fs::remove_file(&own).unwrap();
        place(&folder, b"one").unwrap();
        take_away(&folder).unwrap();
        assert!(!folder.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_its_place_is_replaced_and_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let other = home.path().join("other");
        fs::write(&other, b"two").unwrap();
        std::os::unix::fs::symlink(&other, home.path().join("vapor-voice")).unwrap();
        let path = place(home.path(), b"two").unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        place(home.path(), b"three").unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"two");
    }
}
