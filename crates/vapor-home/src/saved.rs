// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keeps the last screen and the unsent prompt, so that the next start draws at once.

use crate::theme::Colors;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};
use vapor_os::private_file::{self, Create};
use vapor_proto::home::{FORMAT, Home};

const RESTART_PREFIX: &str = "home-screen.restart-";
/// The new program waits for its daemon before it reads this file. An old daemon can take 20
/// seconds to end, and the new one gets another minute to start.
const RESTART_LIFETIME: Duration = Duration::from_secs(10 * 60);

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
        // Read the same Home representation as the live feed. On the common
        // path this avoids constructing and cloning an entire tree of values
        // while a save holds the file lock. Saved screens must be objects.
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        if let Ok(screen) = serde_json::from_slice::<Self>(&bytes)
            && screen.format == FORMAT
        {
            return Some(screen.shared());
        }
        Self::restore(serde_json::from_slice(&bytes).ok()?).map(Self::shared)
    }

    /// A fresh start never inherits another screen's cursor or its answers.
    /// Apply this on read too, for files written by earlier versions.
    fn shared(mut self) -> Self {
        self.parts.remove("focus");
        self.parts.remove("queue");
        if let Some(field) = self
            .parts
            .get_mut("prompt")
            .and_then(|p| p.get_mut("field"))
            .and_then(serde_json::Value::as_object_mut)
        {
            field.remove("at");
        }
        self
    }

    /// The replacement runs in the same process. Only this name is accepted.
    pub fn restart_name() -> String {
        format!("{RESTART_PREFIX}{}.json", std::process::id())
    }

    /// An older program or a failed update may never have taken its draft.
    pub(crate) fn remove_stale_restarts(path: &Path) {
        let Some(entries) = path.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else {
            return;
        };
        let Some(cutoff) = SystemTime::now().checked_sub(RESTART_LIFETIME) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(digits) = name
                .to_str()
                .and_then(|name| name.strip_prefix(RESTART_PREFIX))
                .and_then(|rest| rest.strip_suffix(".json"))
            else {
                continue;
            };
            if digits.starts_with(['0', '+']) || digits.parse::<u32>().is_err() {
                continue;
            }
            let file = entry.path();
            if let Ok(Some(metadata)) = private_file::owned_single_file(&file)
                && let Ok(modified) = metadata.modified()
                && modified < cutoff
            {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    /// Moving the cursor into an empty field leaves nothing to lose.
    pub(crate) fn has_draft(&self) -> bool {
        use serde_json::Value;
        let has_words = |field: &Value| field["text"].as_str().is_some_and(|s| !s.is_empty());
        let any = |list: &Value| list.as_array().is_some_and(|v| !v.is_empty());
        let prompt = self.parts.get("prompt").unwrap_or(&Value::Null);
        let queue = self.parts.get("queue").unwrap_or(&Value::Null);
        // Without a selection the queue saves just the map of nonempty answers.
        let written = queue
            .get("written")
            .filter(|w| w.is_object())
            .unwrap_or(queue);
        has_words(&prompt["field"])
            || any(&prompt["unsent"])
            || any(&prompt["openrouter_queue"])
            || written.as_object().is_some_and(|v| !v.is_empty())
            || queue["finished"]
                .as_array()
                .is_some_and(|v| v.iter().any(|pair| has_words(&pair[1])))
            || queue["ticked"]
                .as_array()
                .is_some_and(|v| v.iter().any(|pair| any(&pair[1])))
    }

    pub(crate) fn write_restart(&self, path: &Path) -> io::Result<()> {
        let path = path.with_file_name(Self::restart_name());
        if let Some(folder) = path.parent().filter(|f| !f.exists()) {
            private_file::create_dir(folder, true)?;
        }
        Self::replace(&path, &serde_json::to_vec(&(std::process::id(), self))?)
    }

    pub(crate) fn take_restart(path: &Path, name: &str) -> Option<Self> {
        if name != Self::restart_name() {
            return None;
        }
        let path = path.with_file_name(name);
        let mut file = private_file::open_regular(&path).ok()?;
        if !private_file::owned_private_regular(&file).ok()? {
            return None;
        }
        let mut bytes = Vec::new();
        let read = file.read_to_end(&mut bytes);
        let modified = file.metadata().and_then(|m| m.modified());
        drop(file);
        std::fs::remove_file(path).ok()?;
        read.ok()?;
        if modified.ok()?.elapsed().ok()? > RESTART_LIFETIME {
            return None;
        }
        let (pid, all): (u32, _) = serde_json::from_slice(&bytes).ok()?;
        if pid != std::process::id() {
            return None;
        }
        Self::restore(all)
    }

    fn restore(mut all: serde_json::Value) -> Option<Self> {
        if !all.is_object() {
            return None;
        }
        if all.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(FORMAT)) {
            all["home"] = serde_json::Value::Null;
            all["format"] = FORMAT.into();
        }
        // Reuse the byte decoder even for a restart or an older file. A
        // second deserializer for every field in Home grows the runtime.
        let read = |value: &serde_json::Value| {
            serde_json::from_slice(&serde_json::to_vec(value).ok()?).ok()
        };
        read(&all).or_else(|| {
            all["home"] = serde_json::Value::Null;
            all["look"] = serde_json::Value::Null;
            read(&all)
        })
    }

    /// Replaces the file in one step, so a crash leaves the old one or the new one.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        self.clone().store(path, true)
    }

    /// A screen with only daemon updates can supply the first picture, but never
    /// replace an existing screen. An older edit cannot authorize a start either.
    pub(crate) fn store(self, path: &Path, active: bool) -> io::Result<()> {
        if !active && (self.home.is_none() || path.exists()) {
            return Ok(());
        }
        if let Some(folder) = path.parent().filter(|f| !f.exists()) {
            private_file::create_dir(folder, true)?;
        }
        let shared = self.shared();
        let bytes = serde_json::to_vec(&shared)?;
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
            if !active || previous == shared {
                return Ok(());
            }
            if previous.edited > shared.edited {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        Self::replace(path, &bytes)
    }

    pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let mut new = std::ffi::OsString::from(".");
        new.push(name);
        new.push(format!(".{}", std::process::id()));
        let new = path.with_file_name(new);
        // A file of a program that crashed with the same number.
        let _ = std::fs::remove_file(&new);
        let done = private_file::open(&new, Create::New)
            .and_then(|mut file| file.write_all(bytes))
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
            let _ = saved.store(&path, true);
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

    // [usage.line] [screen.restart] The first frame can show a saved rate.
    // A damaged summary may cost the preview, never the person's draft.
    #[test]
    fn saved_rates_survive_a_restart_and_bad_rates_leave_the_draft() {
        use vapor_proto::home::{TokenRate, Trend};
        let dir = folder();
        let path = dir.path().join("home-screen.json");
        let mut screen = saved("Fix it");
        let rate = TokenRate {
            tokens: 34_000,
            trend: Some(Trend::Down),
        };
        screen.home.as_mut().unwrap().usage.rates = Some([rate; 3]);
        screen.write(&path).unwrap();
        assert_eq!(Saved::read(&path), Some(screen.clone()));
        screen.write_restart(&path).unwrap();
        assert_eq!(
            Saved::take_restart(&path, &Saved::restart_name()),
            Some(screen.clone())
        );
        let mut bad = serde_json::to_value(&screen).unwrap();
        bad["home"]["usage"]["rates"] = serde_json::json!([false]);
        std::fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
        screen.home = None;
        assert_eq!(Saved::read(&path), Some(screen));
        std::fs::write(&path, format!("[{FORMAT},0,null,{{}},null]")).unwrap();
        assert!(Saved::read(&path).is_none());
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

    // [screen.restart] [screen.letters]
    #[test]
    fn only_the_same_process_can_take_a_fresh_answer_once() {
        let dir = folder();
        let path = dir.path().join("home-screen.json");
        let name = Saved::restart_name();
        let file = dir.path().join(&name);
        let take = || Saved::take_restart(&path, &name);
        assert!(take().is_none());
        let mut screen = saved("draft");
        screen.parts.insert("focus".into(), "queue".into());
        screen.parts.insert("queue".into(), "answer".into());
        screen.write_restart(&path).unwrap();
        assert_ne!(
            private_file::is_private(&file.metadata().unwrap()),
            Some(false)
        );
        assert!(Saved::take_restart(&path, "another.json").is_none());
        assert_eq!(take(), Some(screen.clone()));
        assert!(!file.exists());
        assert!(take().is_none());

        let other = std::process::id().wrapping_add(1);
        Saved::replace(&file, &serde_json::to_vec(&(other, &screen)).unwrap()).unwrap();
        assert!(take().is_none());
        assert!(!file.exists());
        Saved::replace(&file, b"{").unwrap();
        assert!(take().is_none());
        assert!(!file.exists());

        screen.write_restart(&path).unwrap();
        let old = std::time::UNIX_EPOCH;
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(take().is_none());
        assert!(!file.exists());

        // An older copy wrote its focus and answer to the shared file.
        std::fs::write(&path, serde_json::to_vec(&screen).unwrap()).unwrap();
        assert_eq!(Saved::read(&path), Some(saved("draft")));
    }

    // The new program first waits for its daemon, and an old one can take a minute to give way.
    // [screen.restart]
    #[test]
    fn an_answer_outlives_a_slow_change_of_the_daemon() {
        let dir = folder();
        let path = dir.path().join("home-screen.json");
        let mut screen = saved("draft");
        screen.parts.insert("queue".into(), "answer".into());
        screen.write_restart(&path).unwrap();
        let name = Saved::restart_name();
        std::fs::File::options()
            .write(true)
            .open(dir.path().join(&name))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .unwrap();
        // Every screen that starts looks for files that nobody took.
        Saved::remove_stale_restarts(&path);
        assert_eq!(Saved::take_restart(&path, &name), Some(screen));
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
