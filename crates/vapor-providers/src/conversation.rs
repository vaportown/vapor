// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
        // Grok names the session up front. Never infer its id by time.
        ProviderKind::Antigravity | ProviderKind::Grok => return None,
    };
    let mut candidate = None;
    let mut ambiguous = false;
    visit_changed(&dir, depth, since, &mut |path| {
        if !ambiguous
            && (provider != ProviderKind::Codex || is_root_codex_rollout_for_cwd(&path, cwd))
        {
            ambiguous = candidate.replace(path).is_some();
        }
    });
    candidate.filter(|_| !ambiguous)
}

/// The only primary conversation in a directory created for one connection session.
/// Do not guess from timestamps or take a worker thread when the root is missing.
pub fn pinned_conversation(
    provider: ProviderKind,
    config_dir: &Path,
    cwd: &str,
    space: &str,
) -> Option<String> {
    let regular = |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    if !vapor_proto::is_conversation_id(space) {
        return None;
    }
    match provider {
        ProviderKind::Claude => {
            let path = crate::claude::conversation_path(config_dir, cwd, space);
            regular(&path).then(|| space.to_owned())
        }
        ProviderKind::Codex => {
            let mut files = Vec::new();
            visit_changed(
                &config_dir.join("sessions"),
                MAX_WALK_DEPTH,
                SystemTime::UNIX_EPOCH,
                &mut |path| {
                    if is_root_codex_rollout_for_cwd(&path, cwd) {
                        files.push(path);
                    }
                },
            );
            let record = read_first_json_record(files.first()?)?;
            let id = primary_meta(&record)?.get("id")?.as_str()?;
            if !vapor_proto::is_conversation_id(id)
                || files.len() > 1 && !crate::codex::same_history(config_dir, id, &files)
            {
                return None;
            }
            Some(id.to_owned())
        }
        ProviderKind::Grok => {
            crate::grok::transcript(config_dir, cwd, space).map(|_| space.to_owned())
        }
        ProviderKind::Antigravity => {
            let mut found = None;
            for entry in fs::read_dir(config_dir.join("brain")).ok()? {
                let entry = entry.ok()?;
                let name = entry.file_name().into_string().ok()?;
                if entry.file_type().ok()?.is_dir()
                    && vapor_proto::is_conversation_id(&name)
                    && regular(&entry.path().join(".system_generated/logs/transcript.jsonl"))
                    && found.replace(name).is_some()
                {
                    return None;
                }
            }
            found
        }
    }
}

/// Regular, non-hidden `.jsonl` files under `dir` modified at or after `since`.
fn visit_changed(dir: &Path, remaining: usize, since: SystemTime, visit: &mut impl FnMut(PathBuf)) {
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
            visit(path);
        }
    }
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

/// Whether a rollout's first record belongs to a primary Codex session, and not to a worker or
/// a side chat. Its folder says nothing about the client that has it open: with `--cd`, with
/// `--worktree`, or after `codex resume` that client works in another one than it started in.
#[must_use]
pub fn is_primary_codex_record(record: &serde_json::Value) -> bool {
    primary_meta(record).is_some()
}

/// [`is_primary_codex_record`] for a rollout's file.
#[must_use]
pub fn is_primary_codex_rollout(path: &Path) -> bool {
    read_first_json_record(path).is_some_and(|record| is_primary_codex_record(&record))
}

/// Whether a primary Codex session started this rollout in the given folder.
fn is_root_codex_rollout_for_cwd(path: &Path, cwd: &str) -> bool {
    let record = read_first_json_record(path);
    let folder = record.as_ref().and_then(primary_cwd);
    folder.is_some_and(|folder| same_folder(folder, cwd))
}

pub(crate) fn read_first_json_record(path: &Path) -> Option<serde_json::Value> {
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

    // [sessions.reopen]
    #[test]
    fn pinned_sessions_never_guess_a_conversation_from_another_folder_or_worker() {
        let scratch = tempfile::tempdir().unwrap();
        let profile = scratch.path();
        let space = "00000000-0000-4000-8000-000000000001";
        let id = "00000000-0000-4000-8000-000000000002";
        let find = |provider| pinned_conversation(provider, profile, "/work", space);
        let create = |path: PathBuf, contents: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        use ProviderKind::{Antigravity, Claude, Codex};
        create(crate::claude::conversation_path(profile, "/work", id), "");
        assert_eq!(find(Claude), None);
        create(
            crate::claude::conversation_path(profile, "/work", space),
            "",
        );
        assert_eq!(find(Claude).as_deref(), Some(space));

        let transcript = |id: &str| {
            profile
                .join("brain")
                .join(id)
                .join(".system_generated/logs/transcript.jsonl")
        };
        create(transcript(id), "");
        assert_eq!(find(Antigravity).as_deref(), Some(id));
        create(transcript(space), "");
        assert_eq!(find(Antigravity), None);
        let rollout = |file: &str, cwd: &str, source: &str| {
            let first = serde_json::json!({"type":"session_meta","payload":{"id":id, "cwd":cwd, "source":source}});
            create(profile.join("sessions/d").join(file), &first.to_string());
        };
        rollout("worker.jsonl", "/work", "subagent");
        rollout("other.jsonl", "/other", "cli");
        assert_eq!(find(Codex), None);
        rollout("one.jsonl", "/work", "cli");
        assert_eq!(find(Codex).as_deref(), Some(id));
        rollout("two.jsonl", "/work", "cli");
        assert_eq!(find(Codex), None);
    }

    // [sessions.reopen]
    #[test]
    fn a_pinned_codex_rewind_needs_one_linked_history() {
        let tmp = tempfile::tempdir().unwrap();
        let id = "00000000-0000-4000-8000-000000000001";
        let part = "00000000-0000-4000-8000-000000000002";
        let find = || pinned_conversation(ProviderKind::Codex, tmp.path(), "/work", part);
        let sessions = tmp.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let file = |tail: &str| sessions.join(format!("rollout-2026-12-22T11-00-00-{tail}.jsonl"));
        let mut meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/work","source":"cli"}});
        fs::write(file(id), meta.to_string()).unwrap();
        let next = file(&format!("{id}_{part}"));
        fs::write(&next, meta.to_string()).unwrap();
        assert_eq!(find(), None, "a second unlinked file is ambiguous");
        meta["payload"]["history_base"] =
            serde_json::json!({"thread_id":id,"end_byte_offset":meta.to_string().len()});
        fs::write(&next, meta.to_string()).unwrap();
        assert_eq!(find().as_deref(), Some(id));
        fs::create_dir(sessions.join("copy")).unwrap();
        let duplicate = sessions.join("copy").join(next.file_name().unwrap());
        fs::write(&duplicate, meta.to_string()).unwrap();
        assert_eq!(find(), None, "two copies of the continuation");
        fs::remove_file(duplicate).unwrap();
        meta["payload"]["id"] = part.into();
        fs::write(file(part), meta.to_string()).unwrap();
        assert_eq!(find(), None, "two different conversations");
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
        assert!(is_root_codex_rollout_for_cwd(&main, "/work/app"));
        assert!(!is_root_codex_rollout_for_cwd(&main, "/work/other"));
        assert!(is_primary_codex_rollout(&main));
        assert!(
            !is_primary_codex_rollout(&side),
            "a recent side chat cannot own the main prompt"
        );
        assert!(
            !is_primary_codex_rollout(&other),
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
