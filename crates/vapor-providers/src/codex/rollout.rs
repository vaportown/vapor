// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The files in which Codex keeps a conversation, and their copies for another login.

use crate::claude::{Placement, replace_file, undo_placement};
use crate::conversation::read_first_json_record;
use crate::interrupted::{DEFAULT_TAIL_BYTES, read_tail_window};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use vapor_proto::is_conversation_id;

/// Whether the next word is the value of this option of Codex.
#[must_use]
pub fn takes_value(option: &str) -> bool {
    matches!(
        option,
        "-m" | "--model"
            | "-c"
            | "--config"
            | "-s"
            | "--sandbox"
            | "-a"
            | "--ask-for-approval"
            | "-p"
            | "--profile"
            | "-C"
            | "--cd"
            | "-i"
            | "--image"
            | "--add-dir"
            | "--enable"
            | "--disable"
            | "--local-provider"
            | "--remote"
            | "--remote-auth-token-env"
            | "--env"
            | "--color"
    )
}

/// Whether a Codex command line opens a conversation that has begun, and asks it for nothing.
#[must_use]
pub fn only_opens(args: &[String]) -> bool {
    let mut words = args.iter().map(String::as_str);
    // One word after the command names the conversation, unless `--last` does. The next one is
    // a prompt.
    let mut names = None;
    while let Some(word) = words.next() {
        match (word, &mut names) {
            ("--", _) => return false,
            (option, _) if takes_value(option) => {
                words.next();
            }
            ("resume" | "fork", None) => names = Some(1),
            ("--last", Some(left)) => *left -= 1,
            (option, _) if option.starts_with('-') => {}
            (_, Some(left)) => *left -= 1,
            (_, None) => return false,
        }
    }
    names.is_some_and(|left| left >= 0)
}

/// The conversation that a Codex command line opens, or starts a copy of, by its ID.
#[must_use]
pub fn named_conversation(args: &[String]) -> Option<&str> {
    let words = args.iter().map(String::as_str);
    let mut words = words.take_while(|word| *word != "--");
    words.find(|word| matches!(*word, "resume" | "fork"))?;
    words.find(|word| is_conversation_id(word))
}

/// Takes out the options that choose the folder of a new conversation. One that goes on has a
/// folder, and Codex doesn't open it with `--worktree`.
pub fn without_folder(args: &mut Vec<String>) {
    let mut at = 0;
    while let Some(option) = args.get(at).filter(|option| *option != "--") {
        let words = 1 + usize::from(takes_value(option) && at + 1 < args.len());
        let folder = option.starts_with("-C") || option.starts_with("--cd=");
        if folder || option == "--cd" || option == "--worktree" {
            args.drain(at..at + words);
        } else {
            at += words;
        }
    }
}

/// The folder that `--cd` names, as the person spelled it. `--worktree` names none: it makes
/// another checkout of the same project.
pub(crate) fn named_folder(args: &[String]) -> Option<&str> {
    let words = args.iter().map(String::as_str);
    let mut words = words.take_while(|word| *word != "--");
    let mut folder = None;
    while let Some(word) = words.next() {
        let value = takes_value(word).then(|| words.next()).flatten();
        let joined = word.strip_prefix("--cd=").or(word.strip_prefix("-C"));
        if matches!(word, "-C" | "--cd") {
            folder = value;
        } else if let Some(name) = joined {
            folder = Some(name.strip_prefix('=').unwrap_or(name));
        }
    }
    folder
}

/// The name of a file of a conversation, `rollout-<time>-<conversation>.jsonl`. When the person
/// goes back to an earlier prompt, Codex starts another file with the turns from there on,
/// `rollout-<time>-<conversation>_<own ID>.jsonl`.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Name<'a> {
    time: &'a str,
    conversation: &'a str,
    /// By this ID a later file names the one with the turns before its own.
    own: &'a str,
}

impl<'a> Name<'a> {
    fn of(file: &'a Path) -> Option<Self> {
        let name = file.file_name()?.to_str()?;
        let name = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
        let (time, ids) = (name.get(..19)?, name.get(19..)?.strip_prefix('-')?);
        let (conversation, own) = ids.split_once('_').unwrap_or((ids, ids));
        (is_conversation_id(conversation) && is_conversation_id(own)).then_some(Self {
            time,
            conversation,
            own,
        })
    }
}

/// The conversation that a file of Codex belongs to, by the file's name.
#[must_use]
pub fn conversation_of(file: &Path) -> Option<&str> {
    Name::of(file).map(|name| name.conversation)
}

/// Of the conversations that one client has open, the one in which the person asked for something
/// last. After `/new`, `/clear`, `/fork`, or `/resume` Codex keeps the one from before open, and
/// that one can go on working behind the new one. `None` when two fit, or when one can't be read.
#[must_use]
pub fn on_the_screen(files: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let mut files: Vec<_> = files.into_iter().collect();
    if files.len() < 2 {
        return files.pop();
    }
    let mut open = Vec::new();
    for file in files {
        open.push((last_asked(&file).ok()?, file));
    }
    open.sort();
    let (asked, file) = open.pop()?;
    (open.last()?.0 < asked).then_some(file)
}

/// When the person last asked for something in this file, then when the file began. A fork starts
/// with the requests from before. For a goal Codex begins turns by itself, so those don't count.
fn last_asked(file: &Path) -> io::Result<(Option<String>, Option<String>)> {
    let time = |row: &Value| row["timestamp"].as_str().map(str::to_owned);
    let began = read_first_json_record(file).as_ref().and_then(time);
    let asked = last_row(file, |line| {
        if !line.contains("user_message") && !line.contains("UserMessage") {
            return None;
        }
        let row: Value = serde_json::from_str(line).ok()?;
        let item = &row["payload"];
        let asks = item["type"] == "user_message" || item["item"]["type"] == "UserMessage";
        asks.then(|| time(&row)).flatten()
    })?;
    Ok((asked.or_else(|| began.clone()), began))
}

/// What `fits` finds in the last row that has it. One turn can write any number of megabytes
/// behind that row.
fn last_row<T>(file: &Path, fits: impl Fn(&str) -> Option<T>) -> io::Result<Option<T>> {
    let mut look = 16 * DEFAULT_TAIL_BYTES;
    loop {
        let (end, whole) = read_tail_window(file, look)?;
        let found = end.lines().rev().find_map(&fits);
        if whole || found.is_some() {
            return Ok(found);
        }
        look = look.saturating_mul(4);
    }
}

/// The folder in which the last turn of a file worked, or else the one in which it began.
#[must_use]
pub fn folder_of(file: &Path) -> Option<String> {
    let turn = last_row(file, |row| {
        let turn = row
            .contains("turn_context")
            .then(|| serde_json::from_str(row));
        turn?
            .ok()
            .filter(|row: &Value| row["type"] == "turn_context")
    });
    let row = turn.ok()?.or_else(|| read_first_json_record(file))?;
    row["payload"]["cwd"].as_str().map(str::to_owned)
}

/// The files below `folder` in `profile` whose names fit, relative to `profile`. `None` when a
/// folder is a link or can't be read.
fn files(profile: &Path, folder: &str, fits: impl Fn(&Name) -> bool) -> Option<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut dirs = vec![PathBuf::from(folder)];
    while let Some(dir) = dirs.pop() {
        let path = profile.join(&dir);
        if !path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        for entry in path.read_dir().ok()? {
            let entry = entry.ok()?;
            let file = dir.join(entry.file_name());
            if entry.file_type().ok()?.is_dir() {
                // sessions/<year>/<month>/<day>
                if dir.components().count() < 4 {
                    dirs.push(file);
                }
            } else if Name::of(&file).is_some_and(|name| fits(&name)) {
                found.push(file);
            }
        }
    }
    Some(found)
}

/// The file that Codex opens for conversation `id`, relative to `profile`: the last one that it
/// started. If a login has two copies of that one, we cannot tell which one Codex will open.
#[must_use]
pub fn saved_rollout(profile: &Path, id: &str) -> Option<PathBuf> {
    let found = files(profile, "sessions", |name| name.conversation == id)?;
    newest_rollout(&found).map(|(file, _)| file.to_owned())
}

/// The selected file and its own ID, from the matching files of one
/// conversation. Replies supplies a bounded directory listing.
pub(crate) fn newest_rollout(found: &[PathBuf]) -> Option<(&Path, &str)> {
    let last = found.iter().max_by(|a, b| Name::of(a).cmp(&Name::of(b)))?;
    let own = Name::of(last)?.own;
    let copies = found
        .iter()
        .filter(|file| Name::of(file).is_some_and(|name| name.own == own))
        .count();
    (copies == 1).then_some((last.as_path(), own))
}

/// When conversation `id` was written in this login. A file that the person's going back to an
/// earlier prompt started counts before the file from before, however new a copy of that is.
#[must_use]
pub fn last_written(profile: &Path, id: &str) -> Option<(String, SystemTime)> {
    let file = saved_rollout(profile, id)?;
    let time = Name::of(&file)?.time.to_owned();
    Some((
        time,
        fs::metadata(profile.join(&file)).ok()?.modified().ok()?,
    ))
}

/// The file with this ID of its own, relative to `profile`.
fn file_named(profile: &Path, own: &str) -> Option<PathBuf> {
    ["sessions", "archived_sessions"]
        .into_iter()
        .find_map(|folder| files(profile, folder, |name| name.own == own)?.pop())
}

/// The files that `file` builds on, each with the length that it reads of them, the next one
/// first. `None` when one is missing.
fn bases(profile: &Path, file: &Path) -> Option<Vec<(PathBuf, u64)>> {
    let mut found: Vec<(PathBuf, u64)> = Vec::new();
    let mut at = file.to_owned();
    loop {
        let base = &read_first_json_record(&profile.join(&at))?["payload"]["history_base"];
        if base.is_null() {
            return Some(found);
        }
        at = file_named(profile, base["thread_id"].as_str()?)?;
        if at == file || found.iter().any(|(had, _)| *had == at) {
            return None;
        }
        found.push((at.clone(), base["end_byte_offset"].as_u64()?));
    }
}

/// All matching files of a pinned session must belong to the history Codex
/// would actually reopen. A second copy or an unrelated branch is ambiguous.
pub(crate) fn same_history(profile: &Path, id: &str, files: &[PathBuf]) -> bool {
    let Some(last) = saved_rollout(profile, id) else {
        return false;
    };
    let Some(earlier) = bases(profile, &last) else {
        return false;
    };
    let last = profile.join(last);
    files.contains(&last)
        && files.iter().all(|p| {
            conversation_of(p) == Some(id)
                && read_first_json_record(p).is_some_and(|row| row["payload"]["id"] == id)
                && (p == &last
                    || p.strip_prefix(profile)
                        .is_ok_and(|relative| earlier.iter().any(|(base, _)| base == relative)))
        })
}

/// Copies conversation `id` from the login's folder `source` to the same place below `target`,
/// with the files that it builds on, so that `codex resume <id>` finds all of it there.
///
/// A login that had the conversation before remembers its file and opens that one. So another
/// file with later turns would stay unread there, and the conversation is refused. It is also
/// refused where the person went on with it in that login: Codex shows one of the two, and the
/// turns in the other would be gone. A copy that goes on from here stays as it is, and so does
/// one that can't be read: its turns can be newer.
pub fn place_conversation(
    source: &Path,
    target: &Path,
    id: &str,
    now_secs: u64,
) -> Result<Vec<Placement>, String> {
    let missing = || format!("conversation {id} was not found under {}", source.display());
    let file = saved_rollout(source, id).ok_or_else(missing)?;
    if source == target {
        return Ok(Vec::new());
    }
    let record = read_first_json_record(&source.join(&file)).ok_or_else(missing)?;
    if record["type"] != "session_meta" || record["payload"]["id"] != id {
        return Err(missing());
    }
    let bases = bases(source, &file).ok_or_else(missing)?;
    let another = || {
        format!(
            "{} has another state of conversation {id}",
            target.display()
        )
    };
    let unread = |err: io::Error| format!("conversation {id} can't be compared: {err}");
    let empty = matches!(target.join("sessions").symlink_metadata(),
        Err(err) if err.kind() == io::ErrorKind::NotFound);
    let had = if empty {
        Vec::new()
    } else {
        files(target, "sessions", |name| name.conversation == id).ok_or_else(another)?
    };
    if !had.is_empty() && saved_rollout(target, id).as_ref() != Some(&file) {
        return Err(another());
    }
    let mut copies = Vec::new();
    for (base, end) in bases.iter().rev() {
        let own = Name::of(base).map_or("", |name| name.own);
        let to = target.join(file_named(target, own).as_ref().unwrap_or(base));
        // Nobody changes turns that were written, but the conversation of this file can have
        // gone on in either login.
        let has = length(&to).map_err(unread)?.unwrap_or(0);
        let both = has.min(*end);
        if alike(&source.join(base), &to, both).map_err(unread)? < both {
            return Err(another());
        }
        if has < *end {
            copies.push((source.join(base), to));
        }
    }
    let (from, to) = (source.join(&file), target.join(&file));
    // A client that only opened the conversation can have written to it. So a newer copy can
    // lack the last turns.
    let len = length(&from).map_err(unread)?.ok_or_else(missing)?;
    let both = alike(&from, &to, len).map_err(unread)?;
    if both < len {
        if asked_after(&to, both).map_err(unread)? {
            return Err(another());
        }
        copies.push((from, to));
    }
    let mut placed: Vec<Placement> = Vec::new();
    for (from, to) in &copies {
        match replace_file(from, to, id, now_secs) {
            Ok(placement) => placed.push(placement),
            Err(err) => {
                for placement in placed.iter().rev() {
                    undo_placement(placement);
                }
                return Err(err);
            }
        }
    }
    Ok(placed)
}

/// `None` when there is no such file. Another error says nothing about what is in it. The
/// system can have no file handle left for a moment, so this asks again.
fn open(file: &Path) -> io::Result<Option<File>> {
    let mut waits = [20, 100].into_iter();
    loop {
        match (File::open(file), waits.next()) {
            (Ok(file), _) => return Ok(Some(file)),
            (Err(err), _) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            (Err(_), Some(wait)) => std::thread::sleep(Duration::from_millis(wait)),
            (Err(err), None) => return Err(err),
        }
    }
}

fn length(file: &Path) -> io::Result<Option<u64>> {
    let found = open(file)?.map(|file| file.metadata());
    Ok(found.transpose()?.map(|found| found.len()))
}

/// How many bytes the rows have that two files begin with alike, within their first `len` bytes.
fn alike(a: &Path, b: &Path, len: u64) -> io::Result<u64> {
    let (Some(a), Some(b)) = (open(a)?, open(b)?) else {
        return Ok(0);
    };
    let rows = |file: File| BufReader::new(file.take(len)).split(b'\n');
    let mut both = 0;
    for (a, b) in rows(a).zip(rows(b)) {
        let row = a?;
        if row != b? {
            break;
        }
        both += row.len() as u64 + 1;
    }
    Ok(both)
}

/// Whether somebody asked for something in this file after its first `len` bytes.
fn asked_after(file: &Path, len: u64) -> io::Result<bool> {
    let Some(mut file) = open(file)? else {
        return Ok(false);
    };
    file.seek(SeekFrom::Start(len))?;
    for row in BufReader::new(file).split(b'\n') {
        if String::from_utf8_lossy(&row?).contains(r#""role":"user""#) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::Undone;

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

    /// Where the second login keeps nothing of the conversation, unless `change` writes it there.
    fn refused(change: impl Fn(&Path, &Path)) {
        let (_root, a, b) = logins();
        change(&a, &b);
        let had = files(&b, "sessions", |_| true);
        assert!(place_conversation(&a, &b, ID, 5).is_err());
        assert_eq!(
            files(&b, "sessions", |_| true),
            had,
            "a refusal writes nothing"
        );
    }

    fn line(words: &str) -> Vec<String> {
        let words = words.replace("ID", ID);
        words.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn a_command_that_only_opens_a_conversation_asks_for_nothing() {
        for opens in [
            "-m gpt-6.3-astra -c a=b resume ID",
            "resume ID --model gpt-6.3-astra -c a=b --search",
            "resume name",
            "resume",
            "resume --last -m o",
            "fork ID",
        ] {
            assert!(only_opens(&line(opens)), "{opens}");
        }
        for other in [
            "resume ID continue",
            "resume ID -m o -- continue",
            "resume --last continue",
            "-- resume",
            "-p resume",
            "ID",
        ] {
            assert!(!only_opens(&line(other)), "{other}");
        }
    }

    #[test]
    fn a_command_names_a_conversation_by_its_id() {
        for named in ["resume ID", "-m o resume -c a=b ID go on", "fork ID"] {
            assert_eq!(named_conversation(&line(named)), Some(ID), "{named}");
        }
        for other in ["ID", "resume --last", "-- resume ID", "resume -- ID"] {
            assert_eq!(named_conversation(&line(other)), None, "{other}");
        }
    }

    // [limit.switch]
    #[test]
    fn a_conversation_goes_to_another_login_and_back() {
        let (_root, a, b) = logins();
        let file = Path::new(DAY).join(name(".jsonl"));
        let read = |login: &Path| fs::read_to_string(login.join(&file)).unwrap();
        let place = |from: &Path, to: &Path, now| {
            let mut placed = place_conversation(from, to, ID, now).unwrap();
            assert_eq!(placed.len(), 1);
            placed.remove(0)
        };

        let placed = place(&a, &b, 5);
        assert_eq!(placed.path, b.join(&file));
        assert_eq!(read(&b), read(&a));
        assert_eq!(saved_rollout(&b, ID).as_ref(), Some(&file));

        // Two turns later it goes back. The login's shorter file stays beside the longer one,
        // under a name that Codex doesn't take for a conversation.
        let longer = format!("{}one\ntwo\nthree\n", meta(ID, ""));
        write(&b.join(&file), &longer, 2_000);
        let back = place(&b, &a, 77);
        assert_eq!(read(&a), longer);
        let kept = back.moved_aside.clone().unwrap();
        assert!(kept.ends_with(name(".jsonl.before-resume-77")));
        assert_eq!(saved_rollout(&a, ID).as_ref(), Some(&file));

        // Nobody used the copy, so everything is as before.
        assert_eq!(undo_placement(&back), Undone::Removed);
        assert_eq!(read(&a), format!("{}one\n", meta(ID, "")));

        // On its own login nothing is written, and a copy that goes on from here stays.
        for to in [&a, &b] {
            assert_eq!(place_conversation(&a, to, ID, 9), Ok(Vec::new()));
        }
        assert_eq!(read(&b), longer);

        // A client that opened the copy wrote to it after the last turn elsewhere.
        write(&a.join(&file), &format!("{longer}four\n"), 3_000);
        write(&b.join(&file), &format!("{longer}opened\n"), 4_000);
        place(&a, &b, 78);
        assert_eq!(read(&b), read(&a));
    }

    #[test]
    fn a_conversation_that_goes_on_keeps_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(name(".jsonl"));
        let row = |kind: &str, cwd: &str| {
            format!("{{\"type\":\"{kind}\",\"payload\":{{\"cwd\":\"{cwd}\"}}}}\n")
        };
        write(&file, &row("session_meta", "/first"), 1_000);
        assert_eq!(folder_of(&file).as_deref(), Some("/first"));
        let rows = [
            row("session_meta", "/first"),
            row("turn_context", "/second"),
            row("turn_context", "/moved"),
            "{\"type\":\"event_msg\",\"payload\":{\"message\":\"turn_context\"}}\n".into(),
        ];
        write(&file, &rows.concat(), 1_000);
        assert_eq!(folder_of(&file).as_deref(), Some("/moved"));
        assert_eq!(folder_of(&root.path().join("none")), None);

        for typed in [
            &["-C", "export"][..],
            &["-Cexport"],
            &["--cd", "export"],
            &["--cd=export"],
            &["--worktree"],
        ] {
            let rest = ["-m", "-C", "--search", "--", "-C", "export"];
            let line = [&rest[..2], typed, &rest[2..]].concat();
            let mut line: Vec<String> = line.into_iter().map(str::to_owned).collect();
            without_folder(&mut line);
            assert_eq!(line, rest, "{typed:?}");
        }
    }

    /// The person can go on with a conversation in each login, in two windows or without Vapor.
    /// Then either file has turns that the other lacks, and Codex shows only one file there.
    #[test]
    fn turns_that_only_the_other_login_has_stay_where_codex_finds_them() {
        let user = |text: &str| {
            format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\
                 \"content\":[{{\"type\":\"input_text\",\"text\":\"{text}\"}}]}}}}\n"
            )
        };
        let (_root, a, b) = logins();
        let file = Path::new(DAY).join(name(".jsonl"));
        let begun = format!("{}{}", meta(ID, ""), user("Sort the menu."));
        write(&a.join(&file), &begun, 1_000);
        place_conversation(&a, &b, ID, 5).unwrap();
        let there = format!("{begun}{}", user("Check the prices."));
        write(&b.join(&file), &there, 2_000);
        write(
            &a.join(&file),
            &format!("{begun}{}", user("Print the menu.")),
            3_000,
        );
        let placed = place_conversation(&a, &b, ID, 6);
        let left = fs::read_to_string(b.join(&file)).unwrap();
        assert_eq!(left, there, "{placed:?}");
        assert!(placed.is_err(), "{placed:?}");
    }

    #[test]
    fn the_conversation_in_which_the_person_asked_last_is_on_the_screen() {
        const NEXT: &str = "0199c7d2-9b00-7a40-9c1d-0123456789ab";
        let row = |time: &str, payload: &str| {
            format!(
                "{{\"timestamp\":\"2026-12-22T{time}.000Z\",\"type\":\"event_msg\",\
                 \"payload\":{{{payload}}}}}\n"
            )
        };
        let began = |time| row(time, "\"type\":\"started\"");
        let asked = |time| {
            let item = "\"type\":\"item_completed\",\"item\":{\"type\":\"UserMessage\"}";
            row(time, item)
        };
        // An older Codex writes this row.
        let once_asked = |time| row(time, "\"type\":\"user_message\"");
        let turn = |time| row(time, "\"type\":\"task_started\"");
        let output = row(
            "10:03:00",
            &format!("\"output\":\"{}\"", "x".repeat(17 * DEFAULT_TAIL_BYTES)),
        );
        let old = began("09:00:00") + &asked("10:00:00");
        let new = began("10:01:00") + &asked("10:02:00");
        for (case, old, new, seen) in [
            ("a new one", old.clone(), new.clone(), NEXT),
            ("nothing asked yet", old.clone(), began("10:01:00"), NEXT),
            (
                "a goal goes on",
                old.clone() + &turn("10:09:00"),
                new.clone(),
                NEXT,
            ),
            (
                "a fork",
                old.clone(),
                began("10:01:00") + &asked("10:00:00"),
                NEXT,
            ),
            (
                "back again",
                old.clone() + &once_asked("10:05:00"),
                new.clone(),
                ID,
            ),
            (
                "a long turn",
                old.clone(),
                new.clone() + &output + &turn("10:04:00"),
                NEXT,
            ),
            (
                "back again for a long turn",
                old.clone() + &once_asked("10:05:00") + &output + &output,
                new.clone(),
                ID,
            ),
            (
                "a long turn behind",
                old + &output + &turn("10:04:00"),
                new,
                NEXT,
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let [first, second] = [("09-00-00", ID), ("10-01-00", NEXT)].map(|(time, id)| {
                root.path()
                    .join(format!("rollout-2026-12-22T{time}-{id}.jsonl"))
            });
            write(&first, &old, 9_000);
            write(&second, &new, 1_000);
            for open in [[&first, &second], [&second, &first]] {
                let shown = on_the_screen(open.map(PathBuf::clone)).unwrap();
                assert_eq!(conversation_of(&shown), Some(seen), "{case}");
            }
            assert_eq!(on_the_screen([first.clone()]), Some(first.clone()));
            assert_eq!(on_the_screen([first.clone(), first.clone()]), None);
            // One that can't be read can be the one that the person asked last.
            assert_eq!(on_the_screen([first, root.path().join("gone")]), None);
        }
        assert_eq!(on_the_screen([]), None);
    }

    /// The other conversation that the one in [`built`] started from.
    const FIRST: &str =
        "archived_sessions/rollout-2026-12-20T08-00-00-0199c7d2-1111-7a40-9c1d-0123456789ab.jsonl";

    /// Writes a conversation that began as a copy of another one's first turn, and in which the
    /// person went back to an earlier prompt since. Returns its three files, the first one first.
    fn built(login: &Path) -> [PathBuf; 3] {
        let base = |own: &str, text: &str| {
            let end = text.len();
            meta(
                ID,
                &format!(r#","history_base":{{"thread_id":"{own}","end_byte_offset":{end}}}"#),
            )
        };
        let (first, own) = (
            "0199c7d2-1111-7a40-9c1d-0123456789ab",
            "0199c7d2-9999-7a40-9c1d-0123456789ab",
        );
        let copied = format!("{}one\n", meta(first, ""));
        write(&login.join(FIRST), &format!("{copied}two\n"), 500);
        let kept = format!("{}three\n", base(first, &copied));
        let middle = Path::new(DAY).join(name(".jsonl"));
        write(&login.join(&middle), &format!("{kept}four\n"), 1_000);
        let last = Path::new(DAY).join(format!("rollout-2026-12-22T11-00-00-{ID}_{own}.jsonl"));
        write(
            &login.join(&last),
            &format!("{}five\n", base(ID, &kept)),
            2_000,
        );
        [FIRST.into(), middle, last]
    }

    // [limit.switch]
    #[test]
    fn a_conversation_goes_along_with_the_files_that_it_builds_on() {
        let (_root, a, b) = logins();
        let read = |login: &Path, file: &Path| fs::read_to_string(login.join(file)).ok();
        let all = built(&a);
        assert_eq!(saved_rollout(&a, ID).as_ref(), Some(&all[2]));
        assert_eq!(conversation_of(&all[2]), Some(ID));

        let placed = place_conversation(&a, &b, ID, 5).unwrap();
        for file in &all {
            assert_eq!(read(&b, file), read(&a, file));
        }
        assert_eq!(saved_rollout(&b, ID).as_ref(), Some(&all[2]));
        for placement in placed.iter().rev() {
            assert_eq!(undo_placement(placement), Undone::Removed);
        }
        assert!(all.iter().all(|file| read(&b, file).is_none()));

        // The other conversation went on in the second login. Its first turns are the same.
        let own = format!("{}elsewhere\n", read(&a, &all[0]).unwrap());
        write(&b.join(&all[0]), &own, 100);
        assert_eq!(place_conversation(&a, &b, ID, 6).unwrap().len(), 2);
        assert_eq!(read(&b, &all[0]), Some(own));

        // Both have the conversation now, so only its last file changes.
        write(
            &a.join(&all[2]),
            &format!("{}six\n", read(&a, &all[2]).unwrap()),
            u32::MAX.into(),
        );
        assert_eq!(place_conversation(&a, &b, ID, 7).unwrap().len(), 1);
        assert_eq!(read(&b, &all[2]), read(&a, &all[2]));
    }

    #[test]
    fn a_shorter_copy_of_another_conversation_gets_the_turns_that_are_missing() {
        let (_root, a, b) = logins();
        let all = built(&a);
        write(
            &b.join(&all[0]),
            &meta("0199c7d2-1111-7a40-9c1d-0123456789ab", ""),
            100,
        );
        assert_eq!(place_conversation(&a, &b, ID, 5).unwrap().len(), 3);
        let read = |login: &Path| fs::read_to_string(login.join(&all[0])).unwrap();
        assert_eq!(read(&b), read(&a));
    }

    /// The person went on with it in the other login, and that file can't be opened now.
    #[cfg(unix)]
    #[test]
    fn a_conversation_that_cannot_be_read_in_the_other_login_stays_as_it_is_there() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, a, b) = logins();
        let file = Path::new(DAY).join(name(".jsonl"));
        let begun = fs::read_to_string(a.join(&file)).unwrap();
        let newer = format!("{begun}{{\"role\":\"user\"}}\n");
        let had = b.join(&file);
        write(&had, &newer, 500);
        let allow = |mode| fs::set_permissions(&had, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o000);
        assert!(place_conversation(&a, &b, ID, 5).is_err());
        allow(0o600);
        assert_eq!(fs::read_to_string(&had).unwrap(), newer);
        assert_eq!(files(&b, "sessions", |_| true), Some(vec![file]));
    }

    // [limit.switch]
    #[test]
    fn a_conversation_that_would_not_open_whole_stays_with_its_login() {
        let file = |login: &Path| login.join(DAY).join(name(".jsonl"));
        // A file that it builds on is missing, or has other turns in the other login.
        refused(|a, _| fs::remove_file(a.join(&built(a)[0])).unwrap());
        refused(|a, b| {
            let text = fs::read_to_string(a.join(&built(a)[0])).unwrap();
            write(&b.join(FIRST), &text.replace("one", "eins"), 100);
        });
        // The other login knows the conversation from before the person went back, and would
        // open that state.
        refused(|a, b| {
            place_conversation(a, b, ID, 1).unwrap();
            built(a);
        });
        // Two files have the ID, or the file belongs to another conversation.
        refused(|a, _| {
            let twin = a.join("sessions/2026/12/23").join(name(".jsonl"));
            write(&twin, &meta(ID, ""), 2_000);
        });
        refused(|a, _| write(&file(a), &meta("another", ""), 1_000));
        refused(|a, _| write(&file(a), "not a record\n", 1_000));
        // The other login remembers another place for it.
        refused(|_, b| {
            let elsewhere = b.join("sessions/2026/12/23").join(name(".jsonl"));
            write(&elsewhere, &meta(ID, ""), 500);
        });
        refused(|a, _| fs::remove_file(file(a)).unwrap());
        #[cfg(unix)]
        refused(|a, b| {
            fs::rename(a.join("sessions"), b.join("kept")).unwrap();
            std::os::unix::fs::symlink(b.join("kept"), a.join("sessions")).unwrap();
        });
    }
}
