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
use vapor_core::SpawnSpec;
use vapor_os::{command_output::capture, private_file, process::program_version};

type Answers = BTreeMap<String, bool>;
static CACHE: Mutex<BTreeMap<String, Answers>> = Mutex::new(BTreeMap::new());

/// The adapter and primer prepend their options. Among the remaining words,
/// check only Vapor's review defaults and the effort a session can restore.
pub fn session(spec: &mut SpawnSpec, extra: &[String], review: &[&str]) -> Result<(), String> {
    let program = Path::new(&spec.program);
    if !program.ends_with("codex") || !spec.argv.ends_with(extra) {
        return Ok(());
    }
    let prefix = spec.argv.len() - extra.len();
    adapt(program, &mut spec.argv, |index, value| {
        index + 1 < prefix
            || review.windows(2).any(|pair| pair == ["-c", value])
            || value
                .strip_prefix("model_reasoning_effort=")
                .is_some_and(|level| {
                    let level = level.trim_matches('"');
                    level == "none" || crate::mission_routing::supported_effort(level)
                })
    })
}

/// Vapor supplies the entire command line for a background helper.
pub(crate) fn helper(program: &Path, args: &mut Vec<String>) -> Result<(), String> {
    adapt(program, args, |_, _| true)
}

fn adapt(
    program: &Path,
    args: &mut Vec<String>,
    ours: impl Fn(usize, &str) -> bool,
) -> Result<(), String> {
    let options: Vec<_> = args
        .windows(2)
        .enumerate()
        .take_while(|(_, pair)| pair[0] != "--")
        .filter(|(i, pair)| pair[0] == "-c" && ours(*i, &pair[1]))
        .map(|(i, pair)| (i, pair[1].as_str()))
        .collect();
    if options.is_empty() {
        return Ok(());
    }
    let settings: Vec<_> = options.iter().map(|&(_, value)| value).collect();
    let accepted = known(program, &settings);
    let mut omit = None;
    for (index, value) in options {
        if accepted.contains(&value) {
            continue;
        }
        // Only suppressing the update question is optional. New settings
        // must keep their protection until someone reviews them.
        if value == crate::codex::NO_UPDATE_QUESTION[1] {
            omit = Some(index);
            continue;
        }
        let name = value.split_once('=').map_or(value, |(key, _)| key);
        let release = version(program).unwrap_or_else(|| "(version unknown)".into());
        return Err(format!(
            "{REFUSED}{name}` with Codex {release}, so run `vapor update` or install an older Codex."
        ));
    }
    if let Some(i) = omit {
        args.drain(i..i + 2);
    }
    Ok(())
}

pub(crate) const REFUSED: &str = "Vapor can't set `";

fn version(program: &Path) -> Option<String> {
    let bin = executable(program.to_str()?)?;
    let dir = PrivateTempDir::create().ok()?;
    let start = Instant::now();
    let out = capture(probe(&bin, &dir).arg("--version"), 4096, || {
        start.elapsed() >= Duration::from_secs(2)
    })
    .ok()?;
    if !out.status.success() {
        return None;
    }
    // Never echo arbitrary client output into an error or the usage row.
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let word = text
        .split_whitespace()
        .find(|s| s.as_bytes()[0].is_ascii_digit())?;
    let number = word.split_once('-').map_or(word, |(base, _)| base);
    (number.len() <= 32
        && number.split('.').count() == 3
        && number.split('.').all(|part| part.parse::<u32>().is_ok()))
    .then(|| number.to_owned())
}

fn probe(bin: &Path, dir: &PrivateTempDir) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .env("CODEX_HOME", dir.path())
        .current_dir(dir.path());
    cmd
}

/// Return Vapor's `key=value` overrides in order, keeping everything if Codex
/// cannot answer. Only field names and their answers go into the cache.
pub fn known<'a>(program: &Path, settings: &[&'a str]) -> Vec<&'a str> {
    let home = if cfg!(test) {
        None
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    };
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
        let mut cmd = probe(bin, &dir);
        cmd.args(pending.values().flat_map(|&value| ["-c", value]))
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
