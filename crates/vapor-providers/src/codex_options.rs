// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Codex can drop a configuration field in an automatic update. Check the installed
//! program without opening a session or reading the person's profile.

use crate::{claude_usage::PrivateTempDir, mission_routing::executable, stage::stage_atomic_with};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vapor_os::{command_output::capture, private_file, process::program_version};

type Answers = BTreeMap<String, bool>;
static CACHE: Mutex<BTreeMap<String, Answers>> = Mutex::new(BTreeMap::new());

/// Return Vapor's `key=value` overrides in order, keeping everything if Codex
/// cannot answer. Only field names and their answers go into the cache.
pub fn known<'a>(program: &Path, settings: &[&'a str]) -> Vec<&'a str> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let deadline = Instant::now() + Duration::from_secs(2);
    checked(program, settings, home.as_deref(), deadline).unwrap_or_else(|| settings.to_vec())
}

fn checked<'a>(
    program: &Path,
    settings: &[&'a str],
    home: Option<&Path>,
    deadline: Instant,
) -> Option<Vec<&'a str>> {
    let bin = executable(program.to_str()?)?;
    let id = identity(&bin)?;
    let file = home
        .filter(|p| p.is_absolute())
        .map(|p| p.join(format!(".cache/vapor/codex-options-{id}.json")));
    let read = || {
        let input = private_file::open_regular(file.as_ref()?).ok()?;
        serde_json::from_reader(input.take(64 * 1024)).ok()
    };
    let mut cache = CACHE.lock().ok()?;
    let answers = cache
        .entry(id.clone())
        .or_insert_with(|| read().unwrap_or_default());
    let mut pending = BTreeMap::new();
    for &setting in settings {
        let (name, _) = setting.split_once('=')?;
        if !answers.contains_key(name) {
            pending.insert(name, setting);
        }
    }
    if !pending.is_empty() {
        // A slow probe must not hold up a start whose settings we already know.
        drop(cache);
        let found = ask(&bin, pending, deadline)?;
        if identity(&bin)? != id {
            return None;
        }
        cache = CACHE.lock().ok()?;
        let answers = cache.get_mut(&id)?;
        answers.extend(found);
        if let Some(file) = file {
            let _ = stage_atomic_with(&file, |f| {
                serde_json::to_writer(f, answers).map_err(std::io::Error::other)
            });
        }
    }
    let answers = cache.get(&id)?;
    Some(
        settings
            .iter()
            .copied()
            .filter(|s| s.split_once('=').is_some_and(|(name, _)| answers[name]))
            .collect(),
    )
}

fn ask(bin: &Path, mut pending: BTreeMap<&str, &str>, deadline: Instant) -> Option<Answers> {
    let dir = PrivateTempDir::create().ok()?;
    let mut answers = Answers::new();
    while !pending.is_empty() {
        if Instant::now() >= deadline {
            return None;
        }
        let mut cmd = Command::new(bin);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .env("CODEX_HOME", dir.path())
            .current_dir(dir.path())
            .args(pending.values().flat_map(|&value| ["-c", value]))
            .args(["features", "list"]);
        let out = capture(&mut cmd, 256 * 1024, || Instant::now() >= deadline).ok()?;
        if out.status.success() {
            answers.extend(pending.keys().map(|&name| (name.to_owned(), true)));
            break;
        }
        if out.status.code() != Some(1) {
            return None;
        }
        let (name, _) = std::str::from_utf8(&out.stderr)
            .ok()?
            .trim()
            .strip_prefix("Error: unknown configuration field `")?
            .split_once("` for -c/--config.")?;
        // Each retry must remove a field from this very command.
        pending.remove(name)?;
        answers.insert(name.to_owned(), false);
    }
    Some(answers)
}

fn identity(program: &Path) -> Option<String> {
    let path = program.canonicalize().ok()?;
    let version = program_version(&path.metadata().ok()?)?;
    let mut hash = Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(format!("{version:?}"));
    Some(format!("{:x}", hash.finalize()))
}
