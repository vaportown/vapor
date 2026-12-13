// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The CLI and daemon share consent (C1) when [`path`] resolves to the same file.
//! Writers replace the file atomically with mode 0600.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::fsutil;
use crate::time;

/// The consent file's contents. Keys this version does not know are kept as they are,
/// so another app's additions survive a write from here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Consent {
    pub schema: u32,
    pub enabled: bool,
    pub install_id: String,
    /// 32 random bytes as hex. Never sent.
    pub salt: String,
    pub notice_shown_at: Option<String>,
    pub updated_at: String,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Consent {
    /// A new file's contents: fresh identifiers, the notice not yet shown.
    pub fn fresh(enabled: bool) -> Self {
        Self {
            schema: 1,
            enabled,
            install_id: fsutil::uuid_v4(),
            salt: fsutil::hex(&fsutil::random_bytes::<32>()),
            notice_shown_at: None,
            updated_at: time::rfc3339(time::now_secs()),
            other: Map::new(),
        }
    }

    /// New install id and salt (C1 `reset`).
    pub fn rotate(&mut self) {
        self.install_id = fsutil::uuid_v4();
        self.salt = fsutil::hex(&fsutil::random_bytes::<32>());
    }

    fn is_valid(&self) -> bool {
        self.schema >= 1
            && fsutil::is_uuid(&self.install_id)
            && self.salt.len() == 64
            && self.salt.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

/// What reading the consent file found.
#[derive(Clone, Debug, PartialEq)]
pub enum Loaded {
    Missing,
    /// There, but not a consent file this version can use.
    Unreadable,
    Found(Consent),
}

/// Where the consent file lives: `$XDG_CONFIG_HOME/vapor` on Linux when that variable
/// names an absolute folder, else `~/.config/vapor`, on macOS too.
pub fn path(env: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> Option<PathBuf> {
    let linux = vapor_os::paths::Platform::current() == vapor_os::paths::Platform::Linux;
    if linux
        && let Some(xdg) = env("XDG_CONFIG_HOME").map(PathBuf::from)
        && xdg.is_absolute()
    {
        return Some(xdg.join("vapor").join("telemetry.json"));
    }
    Some(home?.join(".config").join("vapor").join("telemetry.json"))
}

/// Reads the consent file at `path`.
pub fn load(path: &Path) -> Loaded {
    match std::fs::read(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Loaded::Missing,
        Err(_) => Loaded::Unreadable,
        Ok(bytes) => match serde_json::from_slice::<Consent>(&bytes) {
            Ok(consent) if consent.is_valid() => Loaded::Found(consent),
            _ => Loaded::Unreadable,
        },
    }
}

/// Reads the consent file, creating it (telemetry on, notice not shown) when it is
/// missing. An unreadable file is left alone.
pub fn load_or_create(path: &Path) -> Loaded {
    match load(path) {
        Loaded::Missing => {
            let fresh = Consent::fresh(true);
            match serde_json::to_vec_pretty(&fresh)
                .map_err(io::Error::other)
                .and_then(|bytes| fsutil::create_private_if_absent(path, &bytes))
            {
                Ok(true) => Loaded::Found(fresh),
                // Another process created it first: use theirs.
                Ok(false) => load(path),
                Err(_) => Loaded::Unreadable,
            }
        }
        other => other,
    }
}

/// The schema this version writes. A file with a higher one is read but never rewritten.
pub const SCHEMA: u32 = 1;

/// The lock every writer of the consent file (and telemetry's `state.json`) holds:
/// `telemetry.lock` beside the consent file.
pub fn lock_path(consent: &Path) -> PathBuf {
    consent.with_file_name("telemetry.lock")
}

/// Holds the consent lock until dropped.
pub fn lock(consent: &Path) -> io::Result<std::fs::File> {
    if let Some(parent) = consent.parent().filter(|p| !p.as_os_str().is_empty()) {
        vapor_os::private_file::create_dir(parent, true)?;
    }
    vapor_os::private_file::lock(&lock_path(consent))
}

fn save(path: &Path, consent: &mut Consent) -> io::Result<()> {
    consent.updated_at = time::rfc3339(time::now_secs());
    let bytes = serde_json::to_vec_pretty(consent).map_err(io::Error::other)?;
    fsutil::write_private_atomic(path, &bytes)
}

/// What [`update`] may do with the file it finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Change an existing, readable file only; a missing one is left missing.
    Existing,
    /// Start from a fresh file when there is none.
    CreateMissing,
    /// Replace even an unreadable or newer-schema file (`vapor telemetry reset --force`).
    Force,
}

/// The error [`update`] returns for a file it will not overwrite.
pub fn refused(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "`{}` cannot be read by this version of Vapor, so telemetry is off and the file is left as it is; run `vapor telemetry reset --force` to replace it",
            path.display()
        ),
    )
}

/// Under the consent lock: reads the file, lets `change` edit it, and writes it back
/// in one step when `change` returns true. Returns the file as it stands afterwards
/// (`None` when it is missing and `mode` is [`Mode::Existing`]). An unreadable or
/// newer-schema file is never rewritten except with [`Mode::Force`].
pub fn update(
    path: &Path,
    mode: Mode,
    change: impl FnOnce(&mut Consent) -> bool,
) -> io::Result<Option<Consent>> {
    let _lock = lock(path)?;
    update_locked(path, mode, change)
}

/// [`update`] for a caller already holding [`lock`].
pub fn update_locked(
    path: &Path,
    mode: Mode,
    change: impl FnOnce(&mut Consent) -> bool,
) -> io::Result<Option<Consent>> {
    let mut consent = match load(path) {
        Loaded::Found(c) if c.schema <= SCHEMA || mode == Mode::Force => c,
        Loaded::Missing if mode == Mode::Existing => return Ok(None),
        Loaded::Missing => Consent::fresh(true),
        Loaded::Unreadable | Loaded::Found(_) if mode == Mode::Force => Consent::fresh(true),
        Loaded::Unreadable | Loaded::Found(_) => return Err(refused(path)),
    };
    if mode == Mode::Force {
        consent.schema = SCHEMA;
    }
    if change(&mut consent) {
        save(path, &mut consent)?;
    }
    Ok(Some(consent))
}

fn written(result: io::Result<Option<Consent>>) -> io::Result<Consent> {
    result?.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
}

/// `vapor telemetry disable`: off, identity kept.
pub fn disable(path: &Path) -> io::Result<Consent> {
    written(update(path, Mode::CreateMissing, |c| {
        c.enabled = false;
        true
    }))
}

/// `vapor telemetry enable`: on, with a new install id and salt.
pub fn enable(path: &Path) -> io::Result<Consent> {
    written(update(path, Mode::CreateMissing, |c| {
        c.enabled = true;
        c.rotate();
        true
    }))
}

/// `vapor telemetry reset`: a new install id and salt. With `force`, an unreadable or
/// newer-schema file is replaced by a fresh one.
pub fn reset(path: &Path, force: bool) -> io::Result<Consent> {
    let mode = if force {
        Mode::Force
    } else {
        Mode::CreateMissing
    };
    written(update(path, mode, |c| {
        c.rotate();
        true
    }))
}

/// Marks the notice shown, only while the file still says enabled and unshown. Returns
/// the file afterwards and whether this call marked it.
pub fn mark_notice_shown(path: &Path) -> io::Result<(Option<Consent>, bool)> {
    let mut marked = false;
    let after = update(path, Mode::Existing, |c| {
        if c.enabled && c.notice_shown_at.is_none() {
            c.notice_shown_at = Some(time::rfc3339(time::now_secs()));
            marked = true;
        }
        marked
    })?;
    Ok((after, marked))
}

/// A new install id after sign-out, only for an existing readable file.
pub fn rotate_existing(path: &Path) -> io::Result<Option<Consent>> {
    update(path, Mode::Existing, |c| {
        c.rotate();
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_path_uses_an_absolute_config_home_only_on_linux() {
        let home = Path::new("/home/test");
        let default = home.join(".config/vapor/telemetry.json");
        for value in [None, Some(""), Some("relative")] {
            let env = |_: &str| value.map(String::from);
            assert_eq!(path(&env, Some(home)).as_ref(), Some(&default));
        }
        let env = |key: &str| (key == "XDG_CONFIG_HOME").then(|| "/custom".to_owned());
        let expected = if vapor_os::paths::Platform::current() == vapor_os::paths::Platform::Linux {
            PathBuf::from("/custom/vapor/telemetry.json")
        } else {
            default
        };
        assert_eq!(path(&env, Some(home)), Some(expected));
    }

    pub(crate) fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapor-telemetry-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_missing_file_is_created_on_with_the_notice_pending() {
        let dir = temp("create");
        let path = dir.join("telemetry.json");
        let Loaded::Found(created) = load_or_create(&path) else {
            panic!("not created")
        };
        assert!(created.enabled);
        assert!(created.notice_shown_at.is_none());
        assert_eq!(load(&path), Loaded::Found(created.clone()));
        let raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["schema"], 1);
        assert!(raw["notice_shown_at"].is_null());
        assert_eq!(
            vapor_os::private_file::is_private(&std::fs::metadata(&path).unwrap()),
            Some(true)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn disable_keeps_the_identity_and_enable_and_reset_rotate_it() {
        let dir = temp("toggle");
        let path = dir.join("telemetry.json");
        let Loaded::Found(first) = load_or_create(&path) else {
            panic!()
        };
        let off = disable(&path).unwrap();
        assert!(!off.enabled);
        assert_eq!(off.install_id, first.install_id);
        let on = enable(&path).unwrap();
        assert!(on.enabled);
        assert_ne!(on.install_id, first.install_id);
        assert_ne!(on.salt, first.salt);
        let reset = reset(&path, false).unwrap();
        assert!(reset.enabled);
        assert_ne!(reset.install_id, on.install_id);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_notice_is_marked_only_while_enabled_and_unshown() {
        let dir = temp("notice");
        let path = dir.join("telemetry.json");
        assert_eq!(mark_notice_shown(&path).unwrap(), (None, false));
        assert!(!path.exists());
        load_or_create(&path);
        disable(&path).unwrap();
        let (after, marked) = mark_notice_shown(&path).unwrap();
        assert!(!marked);
        let after = after.unwrap();
        assert!(!after.enabled && after.notice_shown_at.is_none());
        enable(&path).unwrap();
        assert!(mark_notice_shown(&path).unwrap().1);
        assert!(!mark_notice_shown(&path).unwrap().1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn other_apps_keys_survive_and_bad_files_are_left_alone() {
        let dir = temp("keys");
        let path = dir.join("telemetry.json");
        let mut consent = Consent::fresh(true);
        consent
            .other
            .insert("mac_extra".into(), Value::String("kept".into()));
        save(&path, &mut consent).unwrap();
        let after = disable(&path).unwrap();
        assert_eq!(after.other["mac_extra"], "kept");
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load_or_create(&path), Loaded::Unreadable);
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
        for attempt in [disable(&path), enable(&path), reset(&path, false)] {
            assert_eq!(attempt.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        assert!(mark_notice_shown(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
        let replaced = reset(&path, true).unwrap();
        assert!(replaced.enabled);
        assert_eq!(load(&path), Loaded::Found(replaced));

        let mut newer = Consent::fresh(true);
        newer.schema = 2;
        save(&path, &mut newer).unwrap();
        assert!(matches!(load(&path), Loaded::Found(_)));
        assert!(disable(&path).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
