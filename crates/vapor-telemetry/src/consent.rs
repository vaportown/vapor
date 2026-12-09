//! The consent file every Vapor app on the machine shares (C1):
//! `~/.config/vapor/telemetry.json`, mode 0600, written atomically.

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

/// Writes `consent` to `path` atomically, stamping `updated_at`.
pub fn save(path: &Path, consent: &mut Consent) -> io::Result<()> {
    consent.updated_at = time::rfc3339(time::now_secs());
    let bytes = serde_json::to_vec_pretty(consent).map_err(io::Error::other)?;
    fsutil::write_private_atomic(path, &bytes)
}

/// Applies `change` to the consent file (a fresh one when it is missing or unreadable)
/// and writes it back.
pub fn update(path: &Path, change: impl FnOnce(&mut Consent)) -> io::Result<Consent> {
    let mut consent = match load(path) {
        Loaded::Found(consent) => consent,
        Loaded::Missing | Loaded::Unreadable => Consent::fresh(true),
    };
    change(&mut consent);
    save(path, &mut consent)?;
    Ok(consent)
}

/// `vapor telemetry disable`: off, file kept.
pub fn disable(path: &Path) -> io::Result<Consent> {
    update(path, |c| c.enabled = false)
}

/// `vapor telemetry enable`: on, with a new install id and salt.
pub fn enable(path: &Path) -> io::Result<Consent> {
    update(path, |c| {
        c.enabled = true;
        c.rotate();
    })
}

/// `vapor telemetry reset`: a new install id and salt.
pub fn reset(path: &Path) -> io::Result<Consent> {
    update(path, Consent::rotate)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let reset = reset(&path).unwrap();
        assert!(reset.enabled);
        assert_ne!(reset.install_id, on.install_id);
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
        let _ = std::fs::remove_dir_all(dir);
    }
}
