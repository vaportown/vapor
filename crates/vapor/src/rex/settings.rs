// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the person's own settings for Rex do for Vapor: Remote Control lets it switch groups,
//! and a key goes to its screen from every group. Vapor writes there only after a yes.

use super::find_rex_binary;
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CONTROL: &str = include_str!("control.lua");
/// It needs no Remote Control, because here Rex's app itself asks to switch groups.
const KEY: &str = include_str!("key.lua");
/// Rex has the key when its settings name the file that the daemon keeps for it.
const MARK: &str = "/vapor/rex-screen";
/// Rex's own way back works in every group, and nobody has to set it up.
const BACK: &str =
    "Option+Command+[ goes back to the pane you came from. Rex has that key already.";

/// Whether Rex's app on this computer lets Vapor switch groups. `None` means that no app
/// answered.
pub(crate) fn remote_control() -> Option<bool> {
    let answer = ask(&find_rex_binary()?, &["do", "-e", CONTROL]).ok()?;
    let answer: Value = serde_json::from_str(&answer).ok()?;
    answer["remote_control"].as_bool()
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
    let file = find_rex_binary().and_then(|rex| settings(&rex).ok());
    let text = file.and_then(|file| fs::read(file).ok());
    text.is_some_and(|text| String::from_utf8_lossy(&text).contains(MARK))
}

/// Adds the key to Rex's settings. The person said yes to that.
pub(crate) fn add_key() -> Result<(), String> {
    let rex = find_rex_binary().ok_or("Rex isn't installed.")?;
    let file = settings(&rex)?;
    append(&file, &key(&program()?), || {
        ask(&rex, &["config", "check"])?;
        ask(&rex, &["config", "reload"]).map(drop)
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

/// Adds the lines at the end of the file, once. The file gets its old text back when Rex can't
/// `load` the new one.
fn append(
    file: &Path,
    lines: &str,
    load: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let failed = |error: io::Error| format!("Vapor couldn't write {}: {error}", file.display());
    let old = match fs::read(file) {
        Ok(old) => Some(old),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(failed(error)),
    };
    let text = old.as_deref().unwrap_or_default();
    if String::from_utf8_lossy(text).contains(MARK) {
        return Ok(());
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder).map_err(failed)?;
    }
    // Appending keeps the file's mode, and the link when it is one.
    let mut open = OpenOptions::new();
    let mut open = open.append(true).create(true).open(file).map_err(failed)?;
    let gap = match text.last() {
        None => "",
        Some(b'\n') => "\n",
        Some(_) => "\n\n",
    };
    let written = open.write_all(format!("{gap}{lines}").as_bytes());
    written
        .map_err(failed)
        .and_then(|()| load())
        .inspect_err(|_| {
            let _ = match &old {
                Some(old) => open.set_len(old.len() as u64),
                None => fs::remove_file(file),
            };
        })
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
        append(&file, &key, refused).unwrap();
        assert_eq!(read(), key);

        fs::write(&file, "-- mine").unwrap();
        assert!(append(&file, &key, refused).is_err());
        assert_eq!(read(), "-- mine");
        append(&file, &key, || Ok(())).unwrap();
        assert_eq!(read(), format!("-- mine\n\n{key}"));
    }
}
