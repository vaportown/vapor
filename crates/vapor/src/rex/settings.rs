// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the person's own settings for Rex do for Vapor: Remote Control lets it switch groups,
//! and a key goes to its screen from every group. Vapor writes there only after a yes.

use super::find_rex_binary;
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CONTROL: &str = include_str!("control.lua");
/// It needs no Remote Control, because here Rex's app itself asks to switch groups.
const KEY: &str = include_str!("key.lua");
/// The settings have these lines when they name the file that the daemon keeps for the key.
const MARK: &str = "/vapor/rex-screen";
/// Rex's own way back works in every group, and nobody has to set it up.
const BACK: &str =
    "Option+Command+[ goes back to the pane you came from. Rex has that key already.";

/// Whether Rex's app on this computer lets Vapor switch groups. `None` means that no app
/// answered.
pub(crate) fn remote_control(rex: &Path) -> Option<bool> {
    let answer = ask(rex, &["do", "-e", CONTROL]).ok()?;
    let answer: Value = serde_json::from_str(&answer).ok()?;
    answer["remote_control"].as_bool()
}

/// Whether Rex's app on this computer lets Vapor switch groups. `None` when Rex isn't installed
/// or no app answered.
pub(crate) fn check_remote_control() -> Option<bool> {
    find_rex_binary().and_then(|rex| remote_control(&rex))
}

/// `vapor rex key`: the lines go to standard output, so that a person can append them to the
/// file.
pub(crate) fn print_key() -> Result<(), String> {
    print!("{}", key(&program()?));
    eprintln!(
        "\nAdd these lines to Rex's settings file, ~/.config/rex/init.lua. Then run \
         `rex config reload`.\n{BACK}"
    );
    Ok(())
}

pub(crate) fn has_key() -> bool {
    find_rex_binary().is_some_and(|rex| took_key(&rex) == Ok(true))
}

/// Only the running Rex knows this. It can read another file than the one that a pane names, and
/// it can refuse the lines.
fn took_key(rex: &Path) -> Result<bool, String> {
    let keys = ask(rex, &["keymap", "--json"])?;
    let keys: Value = serde_json::from_str(&keys).unwrap_or_default();
    let mut keys = keys["bindings"].as_array().into_iter().flatten();
    Ok(keys.any(|key| key["action"] == "vapor"))
}

/// Adds the key to Rex's settings. The person said yes to that.
pub(crate) fn add_key() -> Result<(), String> {
    let rex = find_rex_binary().ok_or("Rex isn't installed.")?;
    let file = settings(&rex)?;
    append(&file, &key(&program()?), || {
        ask(&rex, &["config", "check"])?;
        ask(&rex, &["config", "reload"])?;
        if took_key(&rex)? {
            return Ok(());
        }
        Err(format!(
            "Rex didn't take the key from {}. It may read another settings file. Run \
             `vapor rex key` for the lines to add there.",
            file.display()
        ))
    })
}

fn key(vapor: &Path) -> String {
    let path = Value::from(vapor.to_string_lossy());
    KEY.replace("\"VAPOR\"", &path.to_string())
}

/// The path that stays the same when Vapor is updated.
fn program() -> Result<PathBuf, String> {
    let running = vapor_os::update::running_program();
    let running = running.map_err(|error| format!("Vapor couldn't find its program: {error}"))?;
    Ok(crate::daemon::stable_exe_path(&running))
}

/// Where this Rex reads the person's settings. The file needn't exist.
fn settings(rex: &Path) -> Result<PathBuf, String> {
    let report = ask(rex, &["config", "check"])?;
    let path = report.lines().find_map(|line| line.strip_prefix("path: "));
    let path = path.map(PathBuf::from);
    path.ok_or_else(|| "Rex didn't say where its settings are.".into())
}

struct SettingsLock(fs::File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        // A child between fork and exec can keep the file description open.
        let _ = self.0.unlock();
    }
}

fn lock(file: fs::File) -> io::Result<SettingsLock> {
    file.try_lock()?;
    Ok(SettingsLock(file))
}

/// Adds the lines once. Keep the same file open through Rex's check and reload.
fn append(
    file: &Path,
    lines: &str,
    load: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let failed = |error: io::Error| format!("Vapor couldn't write {}: {error}", file.display());
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder).map_err(failed)?;
    }
    // Only exclusive creation gives us permission to remove an empty settings file.
    let mut options = OpenOptions::new();
    options.read(true).append(true);
    let (open, created) = match options.create_new(true).open(file) {
        Ok(open) => (open, true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            (options.create_new(false).open(file).map_err(failed)?, false)
        }
        Err(error) => return Err(failed(error)),
    };
    let mut locked = lock(open).map_err(failed)?;
    let open = &mut locked.0;
    let mut text = Vec::new();
    open.rewind().map_err(failed)?;
    open.read_to_end(&mut text).map_err(failed)?;
    if String::from_utf8_lossy(&text).contains(MARK) {
        // An editor may have saved the lines even though Rex refused the last reload.
        return load();
    }
    let gap = match text.last() {
        None => "",
        Some(b'\n') => "\n",
        Some(_) => "\n\n",
    };
    let added = format!("{gap}{lines}");
    let written = open.write_all(added.as_bytes());
    let original = written.is_err().then_some(text.as_slice());
    written
        .map_err(failed)
        .and_then(|()| load())
        .map_err(|why| {
            if undo(file, open, created, added.as_bytes(), original).is_some() {
                return why;
            }
            format!(
                "{why}\nIn {}, remove only Vapor's lines from `-- Cmd+J` through `rex.bind(\"cmd+j\", \"vapor\")` if present.",
                file.display()
            )
        })
}

/// A short write is safe to undo only after the exact original text. After a
/// failed reload, keep edits before the key and require our entire addition.
fn undo(
    file: &Path,
    open: &mut fs::File,
    created: bool,
    added: &[u8],
    original: Option<&[u8]>,
) -> Option<()> {
    use vapor_os::private_file::{file_change_time, file_identity};

    let before = open.metadata().ok()?;
    let mut contents = Vec::new();
    open.rewind().ok()?;
    open.read_to_end(&mut contents).ok()?;
    let keep = if let Some(original) = original {
        if !added.starts_with(contents.strip_prefix(original)?) {
            return None;
        }
        original.len() as u64
    } else {
        contents.strip_suffix(added)?.len() as u64
    };
    let current = if created {
        file.symlink_metadata()
    } else {
        file.metadata()
    }
    .ok()?;
    if file_identity(&before)? != file_identity(&current)?
        || before.len() != contents.len() as u64
        || before.len() != current.len()
        || file_change_time(&before) != file_change_time(&current)
    {
        return None;
    }
    if created && keep == 0 {
        fs::remove_file(file).ok()
    } else {
        open.set_len(keep).ok()
    }
}

fn ask(rex: &Path, words: &[&str]) -> Result<String, String> {
    let mut command = Command::new(rex);
    let command = command.args(["--autostart=false", "--timeout=5s"]);
    let out = command.args(words).stdin(Stdio::null()).output();
    let out = out.map_err(|error| format!("Rex didn't start: {error}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!("Rex refused: {}", why.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_name_the_program_and_the_file_that_the_daemon_keeps() {
        let lines = key(Path::new("/Users/a \"b\"/bin/vapor"));
        assert!(lines.contains(r#"rex.exec{ "/Users/a \"b\"/bin/vapor", "rex", "open" }"#));
        assert!(lines.contains(MARK) && !lines.contains("VAPOR"), "{lines}");
        assert!(lines.contains("rex.bind(\"cmd+j\", \"vapor\")"));
    }

    #[test]
    fn a_failed_reload_keeps_edits_after_the_key_and_identifies_the_lines_to_remove() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("init.lua");
        let lines = key(Path::new("vapor"));
        for existing in [false, true] {
            if existing {
                fs::write(&file, "-- mine").unwrap();
            }
            let error = append(&file, &lines, || {
                let mut editor = OpenOptions::new().append(true).open(&file).unwrap();
                editor.write_all(b"-- newer\n").unwrap();
                Err("reload failed".into())
            })
            .unwrap_err();
            let prefix = if existing { "-- mine\n\n" } else { "" };
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                format!("{prefix}{lines}-- newer\n")
            );
            assert!(
                error.contains("Cmd+J") && error.contains("init.lua"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_replacement_with_identical_lines_belongs_to_the_editor() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("init.lua");
        let saved = home.path().join("saved");
        let lines = key(Path::new("vapor"));
        for existing in [false, true] {
            if existing {
                fs::write(&file, "-- mine").unwrap();
            }
            let error = append(&file, &lines, || {
                fs::rename(&file, &saved).unwrap();
                fs::write(&file, fs::read(&saved).unwrap()).unwrap();
                Err("reload failed".into())
            })
            .unwrap_err();
            assert!(error.contains("Cmd+J"), "{error}");
            for path in [&saved, &file] {
                assert!(fs::read_to_string(path).unwrap().ends_with(&lines));
            }
        }
    }

    #[test]
    fn rollback_preserves_edits_before_the_key_and_requires_the_exact_suffix() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("init.lua");
        fs::write(&file, "-- mine").unwrap();
        let lines = key(Path::new("vapor"));
        let edited = format!("-- mine changed\n\n{lines}");
        let error = append(&file, &lines, || {
            fs::write(&file, &edited).unwrap();
            Err("reload failed".into())
        })
        .unwrap_err();
        assert_eq!(error, "reload failed");
        assert_eq!(fs::read_to_string(&file).unwrap(), "-- mine changed");
        let changed_key = edited.replace("cmd+j", "cmd+k");
        let error = append(&file, &lines, || {
            fs::write(&file, &changed_key).unwrap();
            Err("reload failed".into())
        })
        .unwrap_err();
        assert!(error.contains("Cmd+J"), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), changed_key);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_sharing_the_file_cannot_keep_the_settings_locked() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("init.lua");
        let writer = lock(fs::File::create(&file).unwrap()).unwrap();
        let inherited = writer.0.try_clone().unwrap();
        let other = OpenOptions::new().append(true).open(&file).unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(writer);
        drop(lock(other).unwrap());
        drop(inherited);
    }

    #[test]
    fn a_short_write_keeps_edits_on_either_side_of_the_join() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("init.lua");
        for edited in [
            "-- edit\n-- Cmd",
            "-- mine\n-- New",
            "-- mine\n-- Cmd+J\n-- more",
        ] {
            fs::write(&file, edited).unwrap();
            let mut open = OpenOptions::new()
                .read(true)
                .append(true)
                .open(&file)
                .unwrap();
            assert!(undo(&file, &mut open, false, b"\n-- Cmd+J", Some(b"-- mine")).is_none());
            assert_eq!(fs::read_to_string(&file).unwrap(), edited);
        }
    }

    /// The disk is full in the middle of the lines. A limit on the size of a file ends a write
    /// in the same way, and only a process of its own can have one.
    #[test]
    fn second_look_a_full_disk_leaves_the_settings_as_they_were() {
        const ALONE: &str = "VAPOR_FULL_DISK_TEST";
        if std::env::var_os(ALONE).is_none() {
            let (_, module) = module_path!().split_once("::").unwrap();
            let test =
                format!("{module}::second_look_a_full_disk_leaves_the_settings_as_they_were");
            let ended = Command::new("/bin/sh")
                .args(["-c", "trap '' XFSZ; ulimit -f 8; exec \"$0\" \"$@\""])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            let failed = String::from_utf8_lossy(&ended.stderr);
            assert!(ended.status.success(), "{said}\n{failed}");
            assert!(said.contains("1 passed"), "{said}\n{failed}");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let full = home.path().join("full");
        fs::write(&full, vec![b'-'; 1 << 20]).unwrap_err();
        let most = usize::try_from(fs::metadata(&full).unwrap().len()).unwrap();
        let file = home.path().join("init.lua");
        let lines = key(Path::new("vapor"));
        let mine = "-".repeat(most - lines.len() / 2);
        fs::write(&file, &mine).unwrap();
        let why = append(&file, &lines, || Ok(())).unwrap_err();
        let now = fs::read_to_string(&file).unwrap();
        let left = now.strip_prefix(&mine).unwrap();
        assert_eq!(left, "", "This part of the lines is still there. {why}");
    }

    #[test]
    fn a_yes_adds_the_key_once_and_a_bad_file_stays_as_it_was() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("rex/init.lua");
        let read = || fs::read_to_string(&file).unwrap_or_default();
        let refused = || Err("no".to_owned());
        let key = format!("-- {MARK}\n");
        // The person has no settings.
        assert!(append(&file, &key, refused).is_err());
        assert!(!file.exists());
        append(&file, &key, || Ok(())).unwrap();
        assert_eq!(read(), key);
        assert_eq!(append(&file, &key, refused), Err("no".to_owned()));
        append(&file, &key, || Ok(())).unwrap();
        assert_eq!(read(), key);

        fs::write(&file, "-- mine").unwrap();
        assert!(append(&file, &key, refused).is_err());
        assert_eq!(read(), "-- mine");
        append(&file, &key, || Ok(())).unwrap();
        assert_eq!(read(), format!("-- mine\n\n{key}"));
    }
}
