// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Codex can drop a configuration field in an automatic update. Check the installed
//! program without opening a session or reading the person's profile.

use crate::codex::{NO_MODEL_NUDGE, NO_UPDATE_QUESTION};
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
    let mut omit = Vec::new();
    for (index, value) in options {
        if accepted.contains(&value) {
            continue;
        }
        // These only hide questions. Keep new settings required until reviewed.
        if value == NO_UPDATE_QUESTION[1] || value == NO_MODEL_NUDGE[1] {
            omit.push(index);
            continue;
        }
        let name = value.split_once('=').map_or(value, |(key, _)| key);
        let release = version(program).unwrap_or_else(|| "(version unknown)".into());
        return Err(format!(
            "{REFUSED}{name}` with Codex {release}, so run `vapor update` or install an older Codex."
        ));
    }
    for i in omit.into_iter().rev() {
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
    checked(program, settings, home.as_deref(), || {
        Instant::now() >= deadline
    })
    .unwrap_or_else(|| settings.to_vec())
}

fn checked<'a>(
    program: &Path,
    settings: &[&'a str],
    home: Option<&Path>,
    expired: impl FnMut() -> bool,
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
        let found = ask(&bin, pending, expired)?;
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

fn ask(
    bin: &Path,
    mut pending: BTreeMap<&str, &str>,
    mut expired: impl FnMut() -> bool,
) -> Option<Answers> {
    let dir = PrivateTempDir::create().ok()?;
    let mut answers = Answers::new();
    while !pending.is_empty() {
        if expired() {
            return None;
        }
        let mut cmd = probe(bin, &dir);
        cmd.args(pending.values().flat_map(|&value| ["-c", value]))
            .args(["features", "list"]);
        let out = capture(&mut cmd, 256 * 1024, &mut expired).ok()?;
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;

    // Change how the second request ends without changing the executable.
    fn codex(home: &Path) -> PathBuf {
        let bin = home.join("codex");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
case "$*" in
    --version) echo 'codex-cli 0.181.0'; exit 0 ;;
    *'features list') echo probe >> "$0.calls" ;;
    *) exit 2 ;;
esac
refuse() {
    printf 'Error: unknown configuration field `%s` for -c/--config. Use a dedicated flag.\n' "$1" >&2
    exit 1
}
case "$*" in *'check_for_update_on_startup='*) refuse check_for_update_on_startup ;; esac
if [ -f "$0.hang" ]; then
    echo $$ > "$0.pid" || exit 2
    kill -STOP "$$"
fi
if [ -f "$0.other" ]; then echo 'invalid value' >&2; exit 1; fi
if [ -f "$0.unrelated" ]; then refuse unrelated; fi
case "$*" in *'sandbox_mode='*) refuse sandbox_mode ;; esac
exit 0
"#,
            0o700,
        );
        bin
    }

    const FIELDS: [&str; 3] = [
        r#"sandbox_mode="workspace-write""#,
        NO_UPDATE_QUESTION[1],
        "notify=[]",
    ];

    #[test]
    fn removes_each_named_field_once_and_reuses_the_answer_across_values() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex(dir.path());
        assert_eq!(known(&bin, &FIELDS), ["notify=[]"]);
        let mut args =
            Vec::from(["-c", FIELDS[1], "-c", "sandbox_mode='read-only'"].map(String::from));
        let before = args.clone();
        let refusal = helper(&bin, &mut args).unwrap_err();
        assert!(refusal.contains("sandbox_mode") && refusal.contains("0.181.0"));
        assert!(refusal.contains("vapor update") && refusal.contains("older Codex"));
        assert_eq!(args, before);
        assert_eq!(
            fs::read_to_string(bin.with_extension("calls"))
                .unwrap()
                .lines()
                .count(),
            3
        );
    }

    /// Starts a session with every option that a release may lose, as the adapter and the
    /// primer put them in front.
    fn starts(bin: &Path) -> Result<Vec<String>, String> {
        let primer = crate::primer::codex_setting();
        let options = [["-c", &primer], NO_UPDATE_QUESTION, NO_MODEL_NUDGE];
        let mut spec = SpawnSpec {
            program: bin.to_string_lossy().into_owned(),
            argv: options.concat().into_iter().map(String::from).collect(),
            env: Vec::new(),
            cwd: "/".into(),
            initial_prompt_via_queue: true,
        };
        session(&mut spec, &[], &[])?;
        Ok(spec.argv)
    }

    /// The words of Codex 0.180.0 for a field, or a table, that it doesn't know.
    fn codex_without(home: &Path, name: &str) -> PathBuf {
        let bin = home.join("codex");
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in\n    --version) echo codex-cli 0.190.0; exit 0 ;;\n    \
             *'-c {name}'*)\n        echo 'Error: unknown configuration field `{name}` for \
             -c/--config. Use a dedicated flag or set the key in config.toml.' >&2\n        \
             exit 1 ;;\nesac\nexit 0\n"
        );
        vapor_test_support::write_executable(&bin, &script, 0o700);
        bin
    }

    /// Second look at codex-options. When Codex loses a whole table, it names only the table,
    /// so nothing is left out and every session ends at once.
    #[test]
    fn second_look_a_session_starts_when_a_whole_table_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex_without(dir.path(), "notice");
        let argv = starts(&bin).unwrap();
        assert!(
            !argv.iter().any(|word| word == NO_MODEL_NUDGE[1]),
            "{argv:?}"
        );
        assert!(argv.iter().any(|word| word == NO_UPDATE_QUESTION[1]));
    }

    /// The same for a table that protects the person: the start is refused with the sentence,
    /// not with Codex's own error.
    #[test]
    fn second_look_a_lost_table_that_protects_the_person_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex_without(dir.path(), "otel");
        let mut args = Vec::from(["-c", r#"otel.exporter="none""#].map(String::from));
        let refusal = helper(&bin, &mut args).unwrap_err();
        assert!(refusal.contains("`otel"), "{refusal}");
    }

    /// The primer explains Vapor to the agent. A person's own `developer_instructions` replace
    /// it without a word, so a release without the field is no reason to refuse every session.
    #[test]
    fn second_look_a_session_starts_without_the_primer() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex_without(dir.path(), "developer_instructions");
        let argv = starts(&bin).unwrap();
        assert_eq!(argv, [NO_UPDATE_QUESTION, NO_MODEL_NUDGE].concat());
    }

    #[test]
    fn an_unexpected_reply_discards_even_an_earlier_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex(dir.path());
        for mode in ["other", "unrelated"] {
            let flag = bin.with_extension(mode);
            fs::write(&flag, "").unwrap();
            assert_eq!(known(&bin, &FIELDS), FIELDS);
            fs::remove_file(flag).unwrap();
        }
        assert_eq!(known(&bin, &FIELDS), ["notify=[]"]);
    }

    #[test]
    fn a_stalled_retry_is_reaped_and_leaves_no_partial_answer() {
        let dir = tempfile::tempdir().unwrap();
        let bin = codex(dir.path());
        let flag = bin.with_extension("hang");
        fs::write(&flag, "").unwrap();
        let pid = bin.with_extension("pid");
        // Expire the shared deadline when the second process signals that it is stuck.
        let expired = || fs::read_to_string(&pid).is_ok_and(|s| s.ends_with('\n'));
        assert_eq!(checked(&bin, &FIELDS, Some(dir.path()), expired), None);
        let child = fs::read_to_string(pid).unwrap().trim().parse().unwrap();
        assert_eq!(vapor_os::process::is_alive(child), Some(false));
        assert!(!dir.path().join(".cache").exists());
        fs::remove_file(flag).unwrap();
        assert_eq!(known(&bin, &FIELDS), ["notify=[]"]);
        assert_eq!(
            fs::read_to_string(bin.with_extension("calls"))
                .unwrap()
                .lines()
                .count(),
            5
        );
    }
}
