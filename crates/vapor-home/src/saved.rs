// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keeps the last screen and the unsent prompt, so that the next start draws at once.

use crate::theme::Colors;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use vapor_os::private_file::{self, Create};
use vapor_proto::home::{FORMAT, Home};

/// What the last screen showed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// The format of `home`. Another version of Vapor may not read it.
    format: u32,
    /// When the person last changed the prompt or its choice, in nanoseconds since the epoch.
    #[serde(default)]
    pub(crate) edited: u64,
    pub home: Option<Home>,
    /// What each part keeps, by its name.
    #[serde(default)]
    pub parts: serde_json::Map<String, serde_json::Value>,
    /// The terminal's colors, so that the first frame has them before the terminal answers.
    #[serde(default)]
    pub look: Option<SavedLook>,
}

/// What the terminal said about itself. Another terminal may answer differently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLook {
    pub terminal: String,
    pub colors: Option<Colors>,
    pub pictures: bool,
}

impl Saved {
    pub fn new(
        home: Option<Home>,
        parts: serde_json::Map<String, serde_json::Value>,
        look: Option<SavedLook>,
    ) -> Self {
        Self {
            format: FORMAT,
            edited: 0,
            home,
            parts,
            look,
        }
    }

    /// The last screen, or nothing when there is none that this version can read. A person's
    /// unsent prompt stays, also when the rest can't be read.
    pub fn read(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let mut all: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        if !all.is_object() {
            return None;
        }
        if all.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(FORMAT)) {
            all["home"] = serde_json::Value::Null;
            all["format"] = FORMAT.into();
        }
        let first = serde_json::from_value(all.clone());
        first
            .or_else(|_| {
                all["home"] = serde_json::Value::Null;
                all["look"] = serde_json::Value::Null;
                serde_json::from_value(all)
            })
            .ok()
    }

    /// Replaces the file in one step, so a crash leaves the old one or the new one.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        self.store(path, true)
    }

    /// A screen with only daemon updates can supply the first picture, but never
    /// replace an existing screen. An older edit cannot authorize a start either.
    pub(crate) fn store(&self, path: &Path, active: bool) -> io::Result<()> {
        if !active && (self.home.is_none() || path.exists()) {
            return Ok(());
        }
        if let Some(folder) = path.parent().filter(|f| !f.exists()) {
            private_file::create_dir(folder, true)?;
        }
        let bytes = serde_json::to_vec(self)?;
        // The lock must survive a rename. A suspended screen must not keep
        // another one from giving back its terminal on a signal.
        let lock = private_file::open(&path.with_added_extension("lock"), Create::OpenOrCreate)?;
        let until = Instant::now() + Duration::from_millis(250);
        while let Err(error) = lock.try_lock() {
            if !matches!(error, std::fs::TryLockError::WouldBlock) || Instant::now() >= until {
                return Err(error.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Some(previous) = Self::read(path) {
            if !active || previous == *self {
                return Ok(());
            }
            if previous.edited > self.edited {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let mut new = std::ffi::OsString::from(".");
        new.push(name);
        new.push(format!(".{}", std::process::id()));
        let new = path.with_file_name(new);
        // A file of a program that crashed with the same number.
        let _ = std::fs::remove_file(&new);
        let done = private_file::open(&new, Create::New)
            .and_then(|mut file| file.write_all(&bytes))
            .and_then(|()| std::fs::rename(&new, path));
        if done.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        done
    }
}

/// Writes screens on a thread of its own, so that drawing never waits for the disk. When
/// several arrive while it writes, only the newest one counts.
pub fn keep(path: std::path::PathBuf) -> (Sender<Saved>, std::thread::JoinHandle<()>) {
    let (into, from) = std::sync::mpsc::channel::<Saved>();
    let thread = std::thread::spawn(move || {
        while let Ok(mut saved) = from.recv() {
            while let Ok(newer) = from.try_recv() {
                saved = newer;
            }
            // Nothing depends on it, and there is no place to report it while the screen
            // is up. The next start then draws without it.
            let _ = saved.write(&path);
        }
    });
    (into, thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn saved(prompt: &str) -> Saved {
        let mut parts = serde_json::Map::new();
        parts.insert("prompt".into(), prompt.into());
        Saved::new(Some(Home::empty()), parts, None)
    }

    #[test]
    fn it_reads_what_it_wrote_and_only_this_user_can() {
        let folder = folder();
        let path = folder.path().join("deeper").join("home-screen.json");
        saved("one").write(&path).unwrap();
        saved("two").write(&path).unwrap();
        assert_eq!(Saved::read(&path), Some(saved("two")));
        let file = std::fs::metadata(&path).unwrap();
        assert_ne!(private_file::is_private(&file), Some(false));
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        let lock = std::fs::metadata(path.with_added_extension("lock")).unwrap();
        assert_ne!(private_file::is_private(&lock), Some(false));
        assert_eq!(left.len(), 2, "only the screen and its lock stay");
    }

    #[test]
    fn a_delayed_save_cannot_bring_back_an_intentionally_cleared_draft() {
        let folder = folder();
        let path = folder.path().join("home-screen.json");
        let mut earlier = saved("old words");
        earlier.edited = 1;
        let mut cleared = saved("");
        cleared.edited = 2;
        earlier.write(&path).unwrap();
        cleared.write(&path).unwrap();
        assert!(earlier.write(&path).is_err());
        assert_eq!(Saved::read(&path), Some(cleared));
    }

    #[test]
    fn an_unsent_prompt_outlives_a_screen_that_cannot_be_read() {
        let folder = folder();
        let path = folder.path().join("home-screen.json");
        let format = format!("\"format\":{FORMAT}");
        for (part, damage) in [
            (format.as_str(), "\"format\":0"),
            ("\"look\":null", "\"look\":7"),
            ("\"rex\":", "\"rexx\":"),
        ] {
            let text = serde_json::to_string(&saved("Fix it")).unwrap();
            assert!(text.contains(part), "{text}");
            std::fs::write(&path, text.replacen(part, damage, 1)).unwrap();
            let read = Saved::read(&path).unwrap();
            assert_eq!(read.home, None, "{damage}");
            assert_eq!(read.parts["prompt"], "Fix it", "{damage}");
        }
        for text in ["{", "[1]", ""] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(Saved::read(&path), None, "{text}");
        }
        assert_eq!(Saved::read(&folder.path().join("none")), None);
    }

    #[test]
    fn the_newest_screen_is_the_one_that_stays() {
        let folder = folder();
        let path = folder.path().join("home-screen.json");
        let (into, thread) = keep(path.clone());
        for i in 0..50 {
            into.send(saved(&i.to_string())).unwrap();
        }
        drop(into);
        thread.join().unwrap();
        assert_eq!(Saved::read(&path), Some(saved("49")));
    }
}
