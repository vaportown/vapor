// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The file in which Codex keeps a conversation, and its copy for another login.

use crate::claude::{Placement, place_file};
use crate::conversation::read_first_json_record;
use std::path::{Path, PathBuf};
use vapor_proto::is_conversation_id;

/// Whether a Codex command line opens a conversation that has begun, and asks it for nothing.
#[must_use]
pub fn only_opens(args: &[String]) -> bool {
    matches!(args, [.., command, id] if command == "resume" && is_conversation_id(id))
}

/// Every file of conversation `id` below `sessions/<year>/<month>/<day>` in `profile`.
/// `None` when that folder is a link, or a folder in it can't be read.
fn rollouts(profile: &Path, id: &str) -> Option<Vec<PathBuf>> {
    let later = format!("-{id}_");
    let mut found = Vec::new();
    let mut dirs = vec![PathBuf::from("sessions")];
    while let Some(dir) = dirs.pop() {
        let path = profile.join(&dir);
        if !path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        for entry in path.read_dir().ok()? {
            let entry = entry.ok()?;
            let file = dir.join(entry.file_name());
            if entry.file_type().ok()?.is_dir() {
                if dir.components().count() < 4 {
                    dirs.push(file);
                }
            } else if first(&file, id)
                || entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("rollout-") && name.contains(&later))
            {
                found.push(file);
            }
        }
    }
    Some(found)
}

/// Whether `file` has the name of the file that conversation `id` started with. After the
/// person goes back to an earlier prompt, Codex starts another one, `rollout-…-<id>_….jsonl`.
fn first(file: &Path, id: &str) -> bool {
    file.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl")))
}

/// The file that conversation `id` started with, relative to `profile`. Codex receives only
/// the id. If two files have it, we cannot tell which one Codex will open.
#[must_use]
pub fn saved_rollout(profile: &Path, id: &str) -> Option<PathBuf> {
    let mut found = rollouts(profile, id)?.into_iter().filter(|f| first(f, id));
    found.next().filter(|_| found.next().is_none())
}

/// Copies conversation `id` from the login's folder `source` to the same place below
/// `target`, so that `codex resume <id>` finds it there. A login that had the conversation
/// before remembers that place, so the copy never goes anywhere else.
///
/// Refuses a conversation that isn't whole in one file: `history_base` names turns that a
/// client reads from another file, and the login's own database says which file is current.
pub fn place_conversation(
    source: &Path,
    target: &Path,
    id: &str,
    now_secs: u64,
) -> Result<Placement, String> {
    let missing = || format!("conversation {id} was not found under {}", source.display());
    let file = saved_rollout(source, id).ok_or_else(missing)?;
    let from = source.join(&file);
    if source == target {
        return place_file(&from, &from, id, now_secs);
    }
    let record = read_first_json_record(&from).ok_or_else(missing)?;
    let meta = &record["payload"];
    if rollouts(source, id).is_none_or(|all| all != [file.clone()])
        || record["type"] != "session_meta"
        || meta["id"] != id
        || !meta["history_base"].is_null()
    {
        return Err(format!("conversation {id} is not whole in one file"));
    }
    let empty = target.join("sessions").symlink_metadata().is_err();
    if !empty && rollouts(target, id).is_none_or(|had| had.iter().any(|other| *other != file)) {
        return Err(format!(
            "{} has another file of conversation {id}",
            target.display()
        ));
    }
    place_file(&from, &target.join(&file), id, now_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::{Undone, undo_placement};
    use std::fs;
    use std::time::{Duration, SystemTime};

    const ID: &str = "0199c7d2-5b1e-7a40-9c1d-0123456789ab";
    const DAY: &str = "sessions/2026/12/22";

    fn name(rest: &str) -> String {
        format!("rollout-2026-12-22T10-00-00-{ID}{rest}")
    }

    fn meta(id: &str, base: &str) -> String {
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"/w/p\"{base}}}}}\n"
        )
    }

    fn write(file: &Path, text: &str, secs: u64) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let open = fs::File::options().write(true).open(file).unwrap();
        open.set_modified(at).unwrap();
    }

    /// Two logins, the first with a conversation of one turn.
    fn logins() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        write(
            &a.join(DAY).join(name(".jsonl")),
            &format!("{}one\n", meta(ID, "")),
            1_000,
        );
        fs::create_dir(&b).unwrap();
        (root, a, b)
    }

    #[test]
    fn a_command_that_only_opens_a_conversation_asks_for_nothing() {
        let line = |words: &str| {
            let words = words.replace("ID", ID);
            only_opens(&words.split(' ').map(str::to_owned).collect::<Vec<_>>())
        };
        assert!(line("--model gpt-6.3-astra -c a=b resume ID"));
        for other in [
            "resume ID continue",
            "resume --last",
            "resume name",
            "ID",
            "fork ID",
        ] {
            assert!(!line(other), "{other}");
        }
    }

    // [move.same-client]
    #[test]
    fn a_conversation_goes_to_another_login_and_back() {
        let (_root, a, b) = logins();
        let file = Path::new(DAY).join(name(".jsonl"));
        let read = |login: &Path| fs::read_to_string(login.join(&file)).unwrap();

        let placed = place_conversation(&a, &b, ID, 5).unwrap();
        assert_eq!(placed.path, b.join(&file));
        assert_eq!(read(&b), read(&a));
        assert_eq!(saved_rollout(&b, ID).as_ref(), Some(&file));

        // Two turns later it goes back. The login's shorter file stays beside the longer one,
        // under a name that Codex doesn't take for a conversation.
        let longer = format!("{}one\ntwo\nthree\n", meta(ID, ""));
        write(&b.join(&file), &longer, 2_000);
        let back = place_conversation(&b, &a, ID, 77).unwrap();
        assert_eq!(read(&a), longer);
        let kept = back.moved_aside.clone().unwrap();
        assert!(kept.ends_with(name(".jsonl.before-resume-77")));
        assert_eq!(saved_rollout(&a, ID).as_ref(), Some(&file));

        // Nobody used the copy, so everything is as before.
        assert_eq!(undo_placement(&back), Undone::Removed);
        assert_eq!(read(&a), format!("{}one\n", meta(ID, "")));

        // On its own login nothing is written, and a newer copy stays.
        assert_eq!(place_conversation(&a, &a, ID, 9).unwrap().wrote, None);
        assert_eq!(place_conversation(&a, &b, ID, 9).unwrap().wrote, None);
        assert_eq!(read(&b), longer);
    }

    // [move.same-client]
    #[test]
    fn a_conversation_that_one_file_does_not_hold_stays_with_its_login() {
        let refused = |change: &dyn Fn(&Path, &Path)| {
            let (_root, a, b) = logins();
            change(&a, &b);
            let had = rollouts(&b, ID);
            assert!(place_conversation(&a, &b, ID, 5).is_err());
            assert_eq!(rollouts(&b, ID), had, "a refusal writes nothing");
        };
        let file = |login: &Path| login.join(DAY).join(name(".jsonl"));
        // After "go back to an earlier prompt" the turns are in the later file, which names
        // the first one for the turns before.
        let base = r#","history_base":{"thread_id":"x","end_ordinal_exclusive":3}"#;
        refused(&|a, _| {
            let later = name("_0199c7d2-9999-7a40-9c1d-0123456789ab.jsonl");
            write(&a.join(DAY).join(later), &meta(ID, base), 2_000);
        });
        // A conversation that started as a copy of another one's first turns.
        refused(&|a, _| write(&file(a), &meta(ID, base), 1_000));
        // Two files have the id, or the file belongs to another conversation.
        refused(&|a, _| {
            let twin = a.join("sessions/2026/12/23").join(name(".jsonl"));
            write(&twin, &meta(ID, ""), 2_000);
        });
        refused(&|a, _| write(&file(a), &meta("another", ""), 1_000));
        refused(&|a, _| write(&file(a), "not a record\n", 1_000));
        // The other login remembers another place for it.
        refused(&|_, b| {
            let elsewhere = b.join("sessions/2026/12/23").join(name(".jsonl"));
            write(&elsewhere, &meta(ID, ""), 500);
        });
        refused(&|a, _| fs::remove_file(file(a)).unwrap());
        #[cfg(unix)]
        refused(&|a, b| {
            fs::rename(a.join("sessions"), b.join("kept")).unwrap();
            std::os::unix::fs::symlink(b.join("kept"), a.join("sessions")).unwrap();
        });
    }
}
