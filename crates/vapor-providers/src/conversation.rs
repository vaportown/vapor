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
    let (dir, depth) = match provider {
        ProviderKind::Claude => (config_dir.join("projects").join(slug_for_cwd(cwd)), 0),
        ProviderKind::Codex => (config_dir.join("sessions"), MAX_WALK_DEPTH),
        ProviderKind::Antigravity => return None,
    };
    let mut candidate = None;
    let mut ambiguous = false;
    visit_changed(&dir, depth, since, &mut |path, _| {
        if !ambiguous
            && (provider != ProviderKind::Codex || is_root_codex_rollout_for_cwd(&path, cwd))
        {
            ambiguous = candidate.replace(path).is_some();
        }
    });
    candidate.filter(|_| !ambiguous)
}

/// Regular, non-hidden `.jsonl` files under `dir` modified at or after `since`.
fn visit_changed(
    dir: &Path,
    remaining: usize,
    since: SystemTime,
    visit: &mut impl FnMut(PathBuf, SystemTime),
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
            if remaining > 0 {
                visit_changed(&path, remaining - 1, since, visit);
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
        if let Ok(modified) = meta.modified()
            && modified >= since
        {
            visit(path, modified);
        }
    }
}

pub(crate) fn visit_codex_rollouts(home: &Path, mut visit: impl FnMut(PathBuf, SystemTime)) {
    visit_changed(
        &home.join("sessions"),
        MAX_WALK_DEPTH,
        SystemTime::UNIX_EPOCH,
        &mut visit,
    );
}

/// A writable rollout can belong to a side chat or a worker even when the
/// process, folder, and source ("cli") match. Only session metadata can bind it.
fn primary_meta(record: &serde_json::Value) -> Option<&serde_json::Value> {
    if record.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let meta = record.get("payload").unwrap_or(record);
    for layer in [meta, record] {
        if layer
            .get("thread_source")
            .is_some_and(|v| !v.is_null() && v.as_str() != Some("user"))
            || layer.get("parent_thread_id").is_some_and(|v| !v.is_null())
            || layer.get("source").is_some_and(|source| {
                source.as_str() == Some("subagent")
                    || source.get("subagent").is_some_and(|sub| !sub.is_null())
            })
        {
            return None;
        }
    }
    Some(meta)
}

fn primary_cwd(record: &serde_json::Value) -> Option<&str> {
    primary_meta(record)?
        .get("cwd")?
        .as_str()
        .filter(|dir| !dir.is_empty())
}

/// A Trail source must already be a unique direct writer in the lease's profile.
/// Older subscription records lack a folder. A recorded folder must agree, and
/// a worker or side chat cannot identify the primary session in either format.
#[must_use]
pub fn primary_codex_source(record: &serde_json::Value, cwd: &str) -> bool {
    primary_meta(record).is_some_and(|meta| {
        meta.get("cwd").is_none_or(|dir| {
            dir.as_str()
                .is_some_and(|s| !s.is_empty() && same_folder(s, cwd))
        })
    })
}

/// Whether a rollout started in the given folder belongs to a primary Codex session.
#[must_use]
pub fn is_root_codex_rollout_for_cwd(path: &Path, cwd: &str) -> bool {
    codex_rollout_matches_primary_cwd(path, cwd) == Some(true)
}

/// A valid record without a session header has no folder evidence. An
/// unreadable file or a mismatched header is a definite non-match.
#[must_use]
pub fn codex_rollout_matches_primary_cwd(path: &Path, cwd: &str) -> Option<bool> {
    let Some(record) = read_first_json_record(path) else {
        return Some(false);
    };
    if record.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
        return None;
    }
    Some(primary_cwd(&record).is_some_and(|dir| same_folder(dir, cwd)))
}

/// Whether the session header identifies a worker or side conversation.
#[must_use]
pub fn is_secondary_codex_rollout(path: &Path) -> bool {
    read_first_json_record(path).is_some_and(|record| {
        record.get("type").and_then(serde_json::Value::as_str) == Some("session_meta")
            && primary_meta(&record).is_none()
    })
}

fn read_first_json_record(path: &Path) -> Option<serde_json::Value> {
    const LIMIT: u64 = 256 * 1024;
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let mut first = String::new();
    if BufReader::new(file)
        .take(LIMIT + 1)
        .read_line(&mut first)
        .ok()? as u64
        > LIMIT
    {
        return None;
    }
    serde_json::from_str(&first).ok()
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
    fn codex_side_chat_and_non_metadata_cannot_become_the_primary_rollout() {
        let home = temp_dir("codex-primary");
        let sessions = home.join("sessions");
        let started = SystemTime::now();
        let main = sessions.join("rollout-main.jsonl");
        let side = sessions.join("rollout-side.jsonl");
        let other = sessions.join("rollout-other.jsonl");
        let write = |path: &Path, source: &str, later| {
            write_at(path, source, started + Duration::from_secs(later));
        };
        write(
            &main,
            r#"{"type":"session_meta","payload":{"source":"cli","thread_source":"user","cwd":"/work/app","id":"main"}}"#,
            0,
        );
        write(
            &side,
            r#"{"type":"session_meta","payload":{"source":"cli","thread_source":"tui_side_chat","forked_from_id":"main","cwd":"/work/app","id":"side"}}"#,
            1,
        );
        write(
            &other,
            r#"{"type":"event_msg","payload":{"cwd":"/work/app","type":"task_started"}}"#,
            2,
        );
        let root = |path| is_root_codex_rollout_for_cwd(path, "/work/app");
        let matches = |path| codex_rollout_matches_primary_cwd(path, "/work/app");
        assert_eq!(matches(&main), Some(true));
        assert_eq!(matches(&side), Some(false));
        assert_eq!(matches(&other), None);
        assert_eq!(
            codex_rollout_matches_primary_cwd(&main, "/work/other"),
            Some(false)
        );
        assert!(is_secondary_codex_rollout(&side));
        assert!(!is_secondary_codex_rollout(&main));
        assert!(!is_secondary_codex_rollout(&other));
        assert!(root(&main));
        assert!(
            !root(&side),
            "a recent side chat cannot own the main prompt"
        );
        assert!(
            !root(&other),
            "only session metadata identifies a recording"
        );
        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app", started),
            Some(main)
        );
        let _ = fs::remove_dir_all(home);
    }

    proptest::proptest! {
        #[test]
        fn only_primary_metadata_can_name_a_codex_folder(
            kind in proptest::option::of(".{0,25}"),
            dir in ".{0,128}",
            source in proptest::option::of(".{0,40}"),
            noise in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..1024)
        ) {
            let metadata = serde_json::json!({
                "type":kind.as_deref().unwrap_or("session_meta"),
                "payload":{"cwd":dir,"thread_source":source,"source":"cli"}
            });
            let valid = kind.as_deref().is_none_or(|v| v == "session_meta")
                && source.as_deref().is_none_or(|v| v == "user") && !dir.is_empty();
            proptest::prop_assert_eq!(primary_cwd(&metadata), valid.then_some(dir.as_str()));
            if let Ok(record) = serde_json::from_slice(&noise) {
                let _ = primary_cwd(&record);
            }
        }
    }

    #[test]
    fn codex_subagent_rollouts_do_not_hide_the_root_conversation() {
        let home = temp_dir("codex-subagents");
        let day = home.join("sessions").join("2026").join("12").join("11");
        let started = SystemTime::now();
        let root =
            day.join("rollout-2026-12-11T00-00-00-11111111-2222-4333-8444-000000000001.jsonl");
        write_at(
            &root,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"11111111-2222-4333-8444-000000000001\",\"cwd\":\"/work/app\",\"source\":\"cli\"}}\n",
            started,
        );
        write_at(
            &day.join("rollout-2026-12-11T00-01-00-11111111-2222-4333-8444-000000000002.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"11111111-2222-4333-8444-000000000002\",\"cwd\":\"/work/app\",\"source\":{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"11111111-2222-4333-8444-000000000001\"}}}}}\n",
            started,
        );
        write_at(
            &day.join("rollout-2026-12-11T00-02-00-11111111-2222-4333-8444-000000000003.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"11111111-2222-4333-8444-000000000003\",\"cwd\":\"/work/app\",\"source\":\"subagent\"}}\n",
            started,
        );

        assert_eq!(
            session_conversation(ProviderKind::Codex, &home, "/work/app", started),
            Some(root)
        );
        let _ = fs::remove_dir_all(home);
    }
}
