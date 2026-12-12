// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which conversation file on disk belongs to one running client.
//!
//! Claude Code and Codex name their conversation files themselves, so a wrapper cannot ask
//! for "this terminal's file". It can only look at which files changed since its client
//! started. When exactly one did, that file is the session's. When several did (another
//! terminal is working in the same folder), nothing is returned: acting on somebody else's
//! conversation is worse than not acting.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_proto::ProviderKind;

use crate::claude::slug_for_cwd;

/// File clocks and the wrapper's clock are read at different moments; a file written this
/// long before the recorded start still counts as written by the client.
const START_SLACK: Duration = Duration::from_secs(2);
const MAX_WALK_DEPTH: usize = 6;

/// The one conversation file a client started at `started` in `cwd` can be writing, or
/// `None` when there is none yet or more than one candidate.
///
/// `config_dir` is the client's own directory: `CLAUDE_CONFIG_DIR` for Claude Code,
/// `CODEX_HOME` for Codex. Antigravity keeps no conversation file this can identify.
#[must_use]
pub fn session_conversation(
    provider: ProviderKind,
    config_dir: &Path,
    cwd: &str,
    started: SystemTime,
) -> Option<PathBuf> {
    let since = started.checked_sub(START_SLACK).unwrap_or(started);
    let mut candidates = match provider {
        ProviderKind::Claude => {
            let dir = config_dir.join("projects").join(slug_for_cwd(cwd));
            let mut found = Vec::new();
            collect_changed(&dir, 0, 0, since, &mut found);
            found
        }
        ProviderKind::Codex => {
            let mut found = Vec::new();
            collect_changed(
                &config_dir.join("sessions"),
                0,
                MAX_WALK_DEPTH,
                since,
                &mut found,
            );
            found.retain(|path| root_rollout_cwd(path).is_some_and(|dir| same_folder(&dir, cwd)));
            found
        }
        ProviderKind::Antigravity => Vec::new(),
    };
    if candidates.len() == 1 {
        candidates.pop()
    } else {
        None
    }
}

/// Regular, non-hidden `.jsonl` files under `dir` modified at or after `since`.
fn collect_changed(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    since: SystemTime,
    found: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if depth < max_depth {
                collect_changed(&path, depth + 1, max_depth, since, found);
            }
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".jsonl") {
            continue;
        }
        if meta.modified().is_ok_and(|modified| modified >= since) {
            found.push(path);
        }
    }
}

fn read_first_json_record(path: &Path) -> Option<serde_json::Value> {
    let file = fs::File::open(path).ok()?;
    let mut first = String::new();
    BufReader::new(file)
        .take(256 * 1024)
        .read_line(&mut first)
        .ok()?;
    serde_json::from_str::<serde_json::Value>(first.trim()).ok()
}

fn is_secondary_codex_record(record: &serde_json::Value) -> bool {
    let payload = record.get("payload");
    let source_is_subagent = payload
        .and_then(|p| p.get("source"))
        .or_else(|| record.get("source"))
        .is_some_and(|source| {
            source.as_str() == Some("subagent")
                || source.get("subagent").is_some_and(|sub| !sub.is_null())
        });
    if source_is_subagent {
        return true;
    }

    // Codex marks side-chat (`tui_side_chat`) and spawned (`subagent`) threads in
    // `thread_source`, while primary user conversations use `"user"` (or omit the field in
    // older Codex builds).
    payload
        .and_then(|p| p.get("thread_source"))
        .or_else(|| record.get("thread_source"))
        .is_some_and(|thread_source| {
            !thread_source.is_null() && thread_source.as_str() != Some("user")
        })
}

/// Whether `path` is a primary Codex rollout (`session_meta` first record, not a side chat or
/// spawned subagent) started in `cwd`.
#[must_use]
pub fn is_root_codex_rollout_for_cwd(path: &Path, cwd: &str) -> bool {
    root_rollout_cwd(path).is_some_and(|dir| same_folder(&dir, cwd))
}

/// Classifies a Codex `.jsonl` rollout against the intended working folder `cwd`.
///
/// - `Some(true)`: primary `session_meta` rollout matching `cwd`.
/// - `Some(false)`: unreadable/invalid file, secondary thread (`tui_side_chat`, `subagent`),
///   or `session_meta` belonging to a different or missing working folder.
/// - `None`: valid JSON first record without a `session_meta` header (legacy fixture).
#[must_use]
pub fn codex_rollout_matches_primary_cwd(path: &Path, cwd: &str) -> Option<bool> {
    let Some(record) = read_first_json_record(path) else {
        return Some(false);
    };
    if record.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
        return None;
    }
    if is_secondary_codex_record(&record) {
        return Some(false);
    }
    let dir = record
        .get("payload")
        .and_then(|payload| payload.get("cwd"))
        .or_else(|| record.get("cwd"))
        .and_then(serde_json::Value::as_str);
    Some(dir.is_some_and(|folder| same_folder(folder, cwd)))
}

/// Whether a Codex `.jsonl` rollout has a `session_meta` marking it as a side chat or spawned
/// subagent thread.
#[must_use]
pub fn is_secondary_codex_rollout(path: &Path) -> bool {
    read_first_json_record(path).is_some_and(|record| is_secondary_codex_record(&record))
}

/// The folder a primary Codex rollout was started in, from its first record.
/// Side-chat (`tui_side_chat`) and spawned subagent rollouts share the parent's `cwd` and are
/// excluded.
fn root_rollout_cwd(path: &Path) -> Option<String> {
    let record = read_first_json_record(path)?;
    if is_secondary_codex_record(&record) {
        return None;
    }
    record
        .get("payload")
        .and_then(|payload| payload.get("cwd"))
        .or_else(|| record.get("cwd"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn same_folder(a: &str, b: &str) -> bool {
    let plain = |p: &str| p.trim_end_matches('/').to_string();
    if plain(a) == plain(b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vapor-conversation-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_at(path: &Path, body: &str, modified: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn claude_session_owns_the_only_file_changed_since_it_started() {
        let config = temp_dir("claude-one");
        let project = config.join("projects").join(slug_for_cwd("/work/app"));
        let started = SystemTime::now();
        let old = started - Duration::from_secs(600);
        write_at(&project.join("old.jsonl"), "{}\n", old);
        write_at(&project.join("mine.jsonl"), "{}\n", started);

        assert_eq!(
            session_conversation(ProviderKind::Claude, &config, "/work/app", started),
            Some(project.join("mine.jsonl"))
        );
        let _ = fs::remove_dir_all(config);
    }

    #[test]
    fn two_files_changed_in_one_folder_belong_to_nobody() {
        let config = temp_dir("claude-two");
        let project = config.join("projects").join(slug_for_cwd("/work/app"));
        let started = SystemTime::now();
        write_at(&project.join("mine.jsonl"), "{}\n", started);
        write_at(&project.join("other-terminal.jsonl"), "{}\n", started);

        assert_eq!(
            session_conversation(ProviderKind::Claude, &config, "/work/app", started),
            None
        );
        let _ = fs::remove_dir_all(config);
    }

    #[test]
    fn nothing_changed_yet_is_no_conversation() {
        let config = temp_dir("claude-none");
        let project = config.join("projects").join(slug_for_cwd("/work/app"));
        let started = SystemTime::now();
        write_at(
            &project.join("old.jsonl"),
            "{}\n",
            started - Duration::from_secs(600),
        );
        assert_eq!(
            session_conversation(ProviderKind::Claude, &config, "/work/app", started),
            None
        );
        assert_eq!(
            session_conversation(ProviderKind::Antigravity, &config, "/work/app", started),
            None
        );
        let _ = fs::remove_dir_all(config);
    }

    #[test]
    fn codex_rollouts_are_matched_by_the_folder_they_started_in() {
        let home = temp_dir("codex");
        let day = home.join("sessions").join("2026").join("01").join("02");
        let started = SystemTime::now();
        write_at(
            &day.join("rollout-mine.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/work/app\"}}\n{}\n",
            started,
        );
        write_at(
            &day.join("rollout-elsewhere.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/work/other\"}}\n",
            started,
        );
        write_at(&day.join("rollout-unreadable.jsonl"), "not json\n", started);

        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app/", started),
            Some(day.join("rollout-mine.jsonl"))
        );

        write_at(
            &day.join("rollout-same-folder.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"/work/app\"}}\n",
            started,
        );
        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app", started),
            None
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn codex_subagent_rollouts_do_not_hide_the_root_conversation() {
        let home = temp_dir("codex-subagents");
        let day = home.join("sessions").join("2026").join("12").join("11");
        let started = SystemTime::now();
        let root =
            day.join("rollout-2026-12-11T00-00-00-01a26313-a47c-7a50-93bb-82c9e20db3df.jsonl");
        write_at(
            &root,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a26313-a47c-7a50-93bb-82c9e20db3df\",\"cwd\":\"/work/app\",\"source\":\"cli\"}}\n",
            started,
        );
        write_at(
            &day.join("rollout-2026-12-11T00-01-00-01a2631f-56e2-78d2-8de9-2073c2ff3595.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a2631f-56e2-78d2-8de9-2073c2ff3595\",\"cwd\":\"/work/app\",\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"01a26313-a47c-7a50-93bb-82c9e20db3df\"}}}}}\n",
            started,
        );
        write_at(
            &day.join("rollout-2026-12-11T00-02-00-01a26343-1a6c-7323-9d9c-3b900c93f8b1.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a26343-1a6c-7323-9d9c-3b900c93f8b1\",\"cwd\":\"/work/app\",\"source\":\"subagent\"}}\n",
            started,
        );

        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app", started),
            Some(root)
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn codex_side_chat_rollout_does_not_hide_or_replace_primary_conversation() {
        let home = temp_dir("codex-side-chat");
        let day = home.join("sessions").join("2026").join("12").join("12");
        let started = SystemTime::now();
        let root =
            day.join("rollout-2026-12-12T00-00-00-01a26313-a47c-7a50-93bb-82c9e20db3df.jsonl");
        let side_chat =
            day.join("rollout-2026-12-12T00-05-00-01a26484-9b99-7120-a110-4b8b517f0001.jsonl");
        write_at(
            &root,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a26313-a47c-7a50-93bb-82c9e20db3df\",\"cwd\":\"/work/app\",\"source\":\"cli\",\"thread_source\":\"user\"}}\n",
            started,
        );
        write_at(
            &side_chat,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"01a26484-9b99-7120-a110-4b8b517f0001\",\"cwd\":\"/work/app\",\"source\":\"cli\",\"thread_source\":\"tui_side_chat\",\"forked_from_id\":\"01a26313-a47c-7a50-93bb-82c9e20db3df\"}}\n",
            started + Duration::from_secs(60),
        );

        assert!(is_root_codex_rollout_for_cwd(&root, "/work/app"));
        assert!(!is_root_codex_rollout_for_cwd(&side_chat, "/work/app"));
        assert_eq!(
            codex_rollout_matches_primary_cwd(&root, "/work/app"),
            Some(true)
        );
        assert_eq!(
            codex_rollout_matches_primary_cwd(&side_chat, "/work/app"),
            Some(false)
        );
        assert_eq!(
            codex_rollout_matches_primary_cwd(&root, "/work/other"),
            Some(false)
        );
        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app", started),
            Some(root)
        );
        let _ = fs::remove_dir_all(home);
    }
}
