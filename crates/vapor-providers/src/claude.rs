// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code provider adapter (`claude` CLI + `CLAUDE_CONFIG_DIR` isolation).

use crate::stage::{
    HandoffAction, HandoffHistory, HandoffSource, capture_watermark, generate_handoff_id,
    handoff_json_path, stage_atomic_with, stage_file_atomic,
};
use serde_json::Value;
use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use vapor_core::contracts::{ProviderAdapter, SpawnSpec};
use vapor_proto::{AccountRecord, HandoffBundle, ProviderKind, PublicTurn, SessionId};

mod branches;
mod inbox;
pub use branches::{Place, copied_for_login, goes_on, which_one};
pub(crate) use inbox::{Inbox, arrived};
pub use inbox::{WAITED, Waiting};

const MAX_RECENT_TURNS: usize = 20;

/// Provider adapter for Anthropic's Claude Code CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeAdapter;

impl ClaudeAdapter {
    pub fn new() -> Self {
        Self
    }
}

/// The name of a folder's own place in Claude Code's `projects/`: its path, with `-` for
/// everything except ASCII letters, digits, and `-` itself.
pub fn slug_for_cwd(cwd: &str) -> String {
    const LONGEST: usize = 200;
    let mut name = String::with_capacity(cwd.len());
    for c in cwd.chars() {
        match c {
            c if joins(c) => {
                name.pop();
                name.push('-');
            }
            c if c.is_ascii_alphanumeric() => name.push(c),
            // An emoji counts as two characters there.
            c => name.extend(std::iter::repeat_n('-', c.len_utf16())),
        }
    }
    // Such a name can stand for the path, and then it stays as it is.
    if name.len() > LONGEST && cwd.contains('/') {
        // The end of a long name is a number made from the whole path, with 36 digits.
        let number = cwd.encode_utf16().fold(0_i32, |number, unit| {
            number.wrapping_mul(31).wrapping_add(unit.into())
        });
        let mut rest = number.unsigned_abs();
        let mut end = Vec::new();
        while rest > 0 {
            end.extend(char::from_digit(rest % 36, 36));
            rest /= 36;
        }
        name.truncate(LONGEST);
        name.push('-');
        name.extend(end.iter().rev());
    }
    name
}

/// Whether Claude Code joins this character with the one before. A Mac can write an accent, or
/// each part of a Korean syllable, as a character of its own.
pub(crate) fn joins(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}'
        | '\u{3099}'..='\u{309a}'
        | '\u{1161}'..='\u{1175}'
        | '\u{11a8}'..='\u{11c2}')
}

/// Finds the most recently modified regular `.jsonl` transcript inside
/// `<config_dir>/projects/<slug_for_cwd(cwd)>/`.
pub fn find_latest_transcript(config_dir: &Path, cwd: &str) -> Option<PathBuf> {
    let project_dir = config_dir.join("projects").join(slug_for_cwd(cwd));
    let entries = fs::read_dir(&project_dir).ok()?;

    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') || !file_name.ends_with(".jsonl") {
            continue;
        }
        let stem = &file_name[..file_name.len() - ".jsonl".len()];
        if stem.is_empty() {
            continue;
        }

        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }

        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let is_newer = match &best {
            None => true,
            Some((best_time, best_path)) => {
                modified > *best_time || (modified == *best_time && path > *best_path)
            }
        };
        if is_newer {
            best = Some((modified, path));
        }
    }

    best.map(|(_, path)| path)
}

pub use vapor_proto::is_conversation_id;

/// The conversation a Claude command line continues or names, if any: the value of
/// `--resume`/`-r` or `--session-id` before `--`. `--fork-session` starts a new one,
/// which only `--session-id` names.
pub fn named_conversation(args: &[String]) -> Option<String> {
    let options: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .take_while(|a| *a != "--")
        .collect();
    let fork = options.contains(&"--fork-session");
    options.iter().enumerate().find_map(|(i, arg)| {
        let value = match *arg {
            "--resume" | "-r" if !fork => options.get(i + 1).copied(),
            "--session-id" => options.get(i + 1).copied(),
            _ => arg
                .strip_prefix("--resume=")
                .filter(|_| !fork)
                .or_else(|| arg.strip_prefix("--session-id=")),
        }?;
        is_conversation_id(value).then(|| value.to_string())
    })
}

/// The options of a command line: what comes before `--`.
fn options(args: &[String]) -> &[String] {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    &args[..end]
}

/// Whether a Claude command line chooses the model (`--model <name>` or `--model=<name>`
/// before `--`). Without one the client uses its own default.
pub fn picks_model(args: &[String]) -> bool {
    options(args)
        .iter()
        .any(|a| a == "--model" || a.starts_with("--model="))
}

/// Whether a Claude command line opens a conversation that has already begun.
pub fn opens_conversation(args: &[String]) -> bool {
    options(args).iter().any(|arg| {
        let name = arg.split_once('=').map_or(arg.as_str(), |(name, _)| name);
        matches!(
            name,
            "-c" | "--continue" | "-r" | "--resume" | "--from-pr" | "--teleport"
        )
    })
}

/// Whether a Claude command line answers without a screen, as a script wants it.
pub fn prints(args: &[String]) -> bool {
    let options = options(args).iter();
    options
        .map(String::as_str)
        .any(|arg| matches!(arg, "-p" | "--print"))
}

/// The conversation a Claude command line resumes by id (`--resume <id>`, `-r <id>` or
/// `--resume=<id>` before `--`), with the index of the argument that holds the id. `None`
/// for `--fork-session`, which continues under a new id, and for a resume without an id.
pub fn resumed_conversation(args: &[String]) -> Option<(usize, String)> {
    if options(args).iter().any(|a| a == "--fork-session") {
        return None;
    }
    resume_source(args)
}

/// Whether a Claude command line opens the client's own list of conversations. What follows
/// `--resume` or `-r` then is no ID, but words to look for.
pub fn opens_its_list(args: &[String]) -> bool {
    let options = options(args);
    let named = |arg: &String| matches!(arg.split('=').next(), Some("--resume" | "-r"));
    options.iter().any(named)
        && resume_source(args).is_none()
        && !options.iter().any(|arg| arg == "--fork-session")
}

/// The conversation a Claude command line forks (`--resume <id> --fork-session`), with the
/// index of the argument that holds the id. The client reads it and writes the fork under
/// a new id.
pub fn forked_conversation(args: &[String]) -> Option<(usize, String)> {
    if !options(args).iter().any(|a| a == "--fork-session") {
        return None;
    }
    resume_source(args)
}

/// The value of the command line's `--session-id`, if it has one.
fn pinned_id(args: &[String]) -> Option<(usize, String)> {
    let options = options(args);
    options
        .iter()
        .enumerate()
        .find_map(|(i, arg)| match arg.as_str() {
            "--session-id" => Some((i + 1, options.get(i + 1)?.clone())),
            _ => Some((i, arg.strip_prefix("--session-id=")?.to_string())),
        })
}

/// Names the fork a `--fork-session` command line makes: `id`, through `--session-id`,
/// unless the command line names it already. Returns the fork's id.
pub fn pin_fork(args: &mut Vec<String>, id: &str) -> Option<String> {
    forked_conversation(args)?;
    if let Some((_, pinned)) = pinned_id(args) {
        return is_conversation_id(&pinned).then_some(pinned);
    }
    let end = options(args).len();
    args.splice(end..end, ["--session-id".to_string(), id.to_string()]);
    Some(id.to_string())
}

/// Turns a `--fork-session` command line into one that resumes `id`, the fork it made:
/// the resumed id becomes `id`, and `--fork-session` and `--session-id` go. Returns
/// whether it was a fork.
pub fn continue_fork(args: &mut Vec<String>, id: &str) -> bool {
    let Some((at, _)) = forked_conversation(args) else {
        return false;
    };
    args[at] = if args[at].starts_with("--resume=") {
        format!("--resume={id}")
    } else {
        id.to_string()
    };
    if let Some((at, _)) = pinned_id(args) {
        if args[at].starts_with("--session-id=") {
            args.remove(at);
        } else {
            args.drain(at - 1..=at);
        }
    }
    let end = options(args).len();
    if let Some(at) = args[..end].iter().position(|a| a == "--fork-session") {
        args.remove(at);
    }
    true
}

/// Takes out what names a conversation in a Claude command line: `--resume`, `-r`,
/// `--session-id`, each with its ID, and `--fork-session`. The options that make a worktree go
/// too, because the conversation goes on in the one that it has.
pub fn without_conversation(args: &mut Vec<String>) {
    while let Some((at, _)) = resume_source(args).or_else(|| pinned_id(args)) {
        let one_word = ["--resume=", "--session-id="]
            .iter()
            .any(|name| args[at].starts_with(name));
        args.drain(if one_word { at } else { at - 1 }..=at);
    }
    let names = |a: &String| matches!(a.split('=').next(), Some("--worktree" | "-w" | "--tmux"));
    while let Some(at) = options(args).iter().position(names) {
        let next = args
            .get(at + 1)
            .filter(|_| matches!(&*args[at], "--worktree" | "-w"));
        let named = next.is_some_and(|name| !name.starts_with('-'));
        args.drain(at..=at + usize::from(named));
    }
    let end = options(args).len();
    if let Some(at) = args[..end].iter().position(|a| a == "--fork-session") {
        args.remove(at);
    }
}

/// The conversation a `--resume <id>` names, whether or not it is forked.
fn resume_source(args: &[String]) -> Option<(usize, String)> {
    let options = options(args);
    options.iter().enumerate().find_map(|(i, arg)| {
        let (at, value) = match arg.as_str() {
            "--resume" | "-r" => (i + 1, options.get(i + 1)?.as_str()),
            _ => (i, arg.strip_prefix("--resume=")?),
        };
        is_conversation_id(value).then(|| (at, value.to_string()))
    })
}

/// Makes `args` resume conversation `id` instead of the one they name, in the same
/// spelling. Returns whether they named one.
pub fn resume_instead(args: &mut [String], id: &str) -> bool {
    let Some((at, _)) = resumed_conversation(args) else {
        return false;
    };
    args[at] = if args[at].starts_with("--resume=") {
        format!("--resume={id}")
    } else {
        id.to_string()
    };
    true
}

/// Puts the ID of the folder's last conversation in the place of `--continue`. Claude Code
/// would take the last one that a single login has. A command without a screen stays as it is,
/// because it can go on with a conversation that a program began.
pub fn name_the_last(args: &mut Vec<String>, profiles: &[PathBuf], cwd: &str) {
    let options = options(args);
    let has = |names: [&str; 2]| options.iter().position(|arg| names.contains(&arg.as_str()));
    if let Some(at) = has(["-c", "--continue"])
        && has(["-p", "--print"]).is_none()
        && let Some(id) = last_conversation(profiles, cwd)
    {
        args.splice(at..=at, ["--resume".into(), id]);
    }
}

/// The conversation in `cwd` that was written last. Like Claude Code, this passes over the
/// ones that a program began and the ones without a message.
fn last_conversation(profiles: &[PathBuf], cwd: &str) -> Option<String> {
    let mut all = Vec::new();
    for profile in profiles {
        for id in conversation_ids(profile, cwd) {
            let path = conversation_path(profile, cwd, &id);
            let written = fs::symlink_metadata(&path).and_then(|meta| meta.modified());
            all.extend(written.ok().map(|written| (written, profile, path, id)));
        }
    }
    all.sort_by_key(|(written, ..)| std::cmp::Reverse(*written));
    let last = all
        .into_iter()
        .find(|(_, profile, path, _)| a_person_began(profile, path));
    last.map(|(.., id)| id)
}

fn a_person_began(profile: &Path, conversation: &Path) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        r#type: Option<String>,
        is_sidechain: Option<bool>,
        entrypoint: Option<String>,
    }
    let Ok(file) = open_profile_transcript(profile, conversation) else {
        return false;
    };
    let rows = BufReader::new(file).lines().map_while(Result::ok);
    rows.filter_map(|row| serde_json::from_str::<Row>(&row).ok())
        .find(|row| row.r#type.as_deref() == Some("user") && row.is_sidechain != Some(true))
        .is_some_and(|row| !row.entrypoint.is_some_and(|by| by.starts_with("sdk-")))
}

/// The folder of a Claude login: the saved one, or the one that the person's shell names.
/// Nothing means the folder that Claude Code finds by itself.
pub fn login_folder(account: &AccountRecord) -> Option<PathBuf> {
    match account.config_dir.as_deref().filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(dir.into()),
        None => crate::claude_auth::inherited_profile(),
    }
}

/// The email address of the account a Claude profile is signed in to, as the client keeps
/// it in the profile's settings, or in `~/.claude.json` without a profile.
pub fn signed_in_email(config_dir: Option<&Path>, home: Option<&Path>) -> Option<String> {
    match config_dir {
        Some(dir) => email_in(&crate::claude_auth::settings_file(dir)),
        None => email_in(&home?.join(".claude.json")),
    }
}

/// `oauthAccount.emailAddress` in a settings file of Claude Code. `None` when the file, the
/// field or a usable address is missing.
pub(crate) fn email_in(path: &Path) -> Option<String> {
    use std::io::Read;
    #[derive(serde::Deserialize)]
    struct Profile {
        #[serde(rename = "oauthAccount")]
        account: Option<Account>,
    }
    #[derive(serde::Deserialize)]
    struct Account {
        #[serde(rename = "emailAddress")]
        email: Option<String>,
    }
    /// `.claude.json` keeps every project's history too; more than this is not one.
    const MOST: u64 = 64 * 1024 * 1024;
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MOST {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let profile: Profile =
        serde_json::from_reader(std::io::BufReader::new(file.take(MOST))).ok()?;
    let email = profile.account?.email?;
    let email = email.trim();
    (email.contains('@') && !email.chars().any(char::is_whitespace)).then(|| email.to_string())
}

/// The ids of the conversations `profile` keeps for a session in `cwd`.
pub fn conversation_ids(profile: &Path, cwd: &str) -> std::collections::BTreeSet<String> {
    let dir = profile.join("projects").join(slug_for_cwd(cwd));
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".jsonl")?;
            is_conversation_id(id).then(|| id.to_string())
        })
        .collect()
}

/// The conversation Claude Code made when it copied conversation `original` from another
/// account into `profile`: a transcript under the session's project folder that is not one
/// of `known` (the ids there before the client was asked), written since `since`, whose
/// first record says the signed-in account owns it by login
/// (`{"type":"session-owner","via":"login","sessionId":<its id>}`). An earlier copy keeps
/// that record, so only a new id counts. `None` unless exactly one transcript qualifies:
/// two copies in the same moment, by this session and another, cannot be told apart.
pub fn find_copied_conversation(
    profile: &Path,
    cwd: &str,
    original: &str,
    known: &std::collections::BTreeSet<String>,
    since: SystemTime,
) -> Option<String> {
    use std::io::{BufRead, Read};
    /// The first record is short; a longer first line is not the owner record.
    const FIRST_LINE: u64 = 64 * 1024;
    let dir = profile.join("projects").join(slug_for_cwd(cwd));
    let mut found = None;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".jsonl"))
            .filter(|id| *id != original && !known.contains(*id) && is_conversation_id(id))
        else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || meta.modified().map_or(true, |at| at < since) {
            continue;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut first = String::new();
        if std::io::BufReader::new(file.take(FIRST_LINE))
            .read_line(&mut first)
            .is_err()
        {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(first.trim_end()) else {
            continue;
        };
        if record["type"] == "session-owner"
            && record["via"] == "login"
            && record["sessionId"] == id
        {
            if found.is_some() {
                return None;
            }
            found = Some(id.to_string());
        }
    }
    found
}

/// Where one account keeps conversation `id` of a session in `cwd`.
pub fn conversation_path(config_dir: &Path, cwd: &str, id: &str) -> PathBuf {
    config_dir
        .join("projects")
        .join(slug_for_cwd(cwd))
        .join(format!("{id}.jsonl"))
}

/// The project in which `profile` keeps conversation `id`, or the one for `cwd` when it has
/// none. `/cd` and a worktree move the conversation to another one, and a login that had it
/// before keeps its older copy. A project has the name that its folder's path becomes in a
/// profile, so that name can stand for the path.
pub fn project_of(profile: &Path, id: &str, cwd: &str) -> String {
    let found = find_conversation_anywhere(&[profile.to_owned()], id);
    let name = found
        .as_ref()
        .and_then(|found| found.path.parent()?.file_name()?.to_str());
    name.map_or_else(|| slug_for_cwd(cwd), str::to_owned)
}

/// The folder to which conversation `id` of `profile` belongs, if both are there. Claude Code
/// finds the conversation only from that one. `cwd` is where its session worked last.
pub fn folder_of(profile: &Path, id: &str, cwd: &str) -> Option<String> {
    let found = find_conversation_anywhere(&[profile.to_owned()], id)?;
    let folder = if found.path == conversation_path(profile, cwd, id) {
        cwd.to_owned()
    } else {
        found.recorded_cwd().ok()??
    };
    Path::new(&folder).is_dir().then_some(folder)
}

/// A copy of a Claude conversation kept in one profile, found by
/// [`find_conversation_anywhere`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundConversation {
    /// The profile (a Claude config dir) that keeps this copy.
    pub profile: PathBuf,
    /// The transcript: `<profile>/projects/<slug>/<id>.jsonl`.
    pub path: PathBuf,
    /// When the transcript was last written.
    pub modified: SystemTime,
}

impl FoundConversation {
    /// Reads the working directory from a regular transcript under its own profile.
    pub fn recorded_cwd(&self) -> std::io::Result<Option<String>> {
        self.open_with_cwd().map(|(_, cwd)| cwd)
    }

    /// Read the working directory and keep that same descriptor available for adoption.
    pub fn open_with_cwd(&self) -> std::io::Result<(fs::File, Option<String>)> {
        let file = open_profile_transcript(&self.profile, &self.path)?;
        let project = self.path.parent().and_then(Path::file_name);
        let project = project.and_then(|name| name.to_str()).unwrap_or_default();
        let cwd = cwd_from_transcript(&file, project)?;
        Ok((file, cwd))
    }
}

fn open_profile_transcript(profile: &Path, path: &Path) -> std::io::Result<fs::File> {
    let relative = path.strip_prefix(profile).map_err(std::io::Error::other)?;
    vapor_os::private_file::open_regular_below(profile, relative)
}

/// The newest copy of conversation `id` kept in any of `profiles`, whatever folder it
/// ran in. Only regular files count, never a link. When two copies were last written at
/// the same moment, the profile listed first wins.
pub fn find_conversation_anywhere(profiles: &[PathBuf], id: &str) -> Option<FoundConversation> {
    if !is_conversation_id(id) {
        return None;
    }
    let mut best: Option<FoundConversation> = None;
    for profile in profiles {
        let projects = profile.join("projects");
        if !fs::symlink_metadata(&projects).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(projects) = fs::read_dir(projects) else {
            continue;
        };
        for project in projects.flatten() {
            let path = project.path().join(format!("{id}.jsonl"));
            let Ok(modified) = open_profile_transcript(profile, &path)
                .and_then(|file| file.metadata())
                .and_then(|metadata| metadata.modified())
            else {
                continue;
            };
            if best.as_ref().is_none_or(|b| modified > b.modified) {
                best = Some(FoundConversation {
                    profile: profile.clone(),
                    path,
                    modified,
                });
            }
        }
    }
    best
}

/// The folder that Claude Code files a session under: the last one named by a record, or a
/// folder above it, that belongs to `project`. A client can work further down. When no record
/// near the end names such a folder, the last absolute one.
fn cwd_from_transcript(file: &fs::File, project: &str) -> std::io::Result<Option<String>> {
    #[derive(serde::Deserialize)]
    struct Record {
        cwd: Option<String>,
    }
    let folder = |line: &[u8]| {
        let cwd = serde_json::from_slice::<Record>(line).ok()?.cwd?;
        Path::new(&cwd).is_absolute().then_some(cwd)
    };
    let filed = last_in_transcript(file.try_clone()?, |line| {
        let cwd = folder(line)?;
        let above = Path::new(&cwd).ancestors().filter_map(Path::to_str);
        let mut above = above.filter(|above| slug_for_cwd(above) == project);
        above.next().map(str::to_owned)
    })?;
    match filed {
        Some(cwd) => Ok(Some(cwd)),
        None => last_in_transcript(file.try_clone()?, folder),
    }
}

/// What `read` finds in the last record that it finds something in. Reads only the end of the
/// file, since a transcript can run to hundreds of megabytes.
fn last_in_transcript<T>(
    mut file: fs::File,
    read: impl Fn(&[u8]) -> Option<T>,
) -> std::io::Result<Option<T>> {
    use std::io::{Read, Seek, SeekFrom};
    /// The tail read first, then a longer one when a long record fills the first.
    const TAILS: [u64; 2] = [256 * 1024, 4 * 1024 * 1024];
    let len = file.metadata()?.len();
    for tail in TAILS {
        let start = len.saturating_sub(tail);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        (&mut file).take(tail).read_to_end(&mut bytes)?;
        // A read that starts mid-file starts mid-record: skip to the first whole line.
        let whole = if start > 0 {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(at) => &bytes[at + 1..],
                None => continue,
            }
        } else {
            &bytes[..]
        };
        let found = whole.split(|&b| b == b'\n').rev().find_map(&read);
        if found.is_some() || start == 0 {
            return Ok(found);
        }
    }
    Ok(None)
}

/// What [`place_conversation`] did, so a placement nobody used can be taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Where the conversation is resumable now.
    pub path: PathBuf,
    /// The file this placement wrote at `path`, when it wrote one: its length,
    /// modification time, and a digest of its bytes. `None` when the copy already there
    /// was kept as it was.
    pub wrote: Option<FileStamp>,
    /// Where the older copy that stood at `path` was moved aside, if one was.
    pub moved_aside: Option<PathBuf>,
    /// The copy the placement was made from, which must still be there for the placement
    /// to be taken back.
    pub source: PathBuf,
}

/// A file's length, modification time, and a digest of its bytes, to tell whether it
/// changed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: SystemTime,
    pub digest: [u8; 32],
}

impl FileStamp {
    /// The stamp of the regular file at `path`; `None` for anything else.
    pub fn of(path: &Path) -> Option<Self> {
        use sha2::Digest as _;
        use std::io::Read as _;
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let mut hasher = sha2::Sha256::new();
        let mut file = fs::File::open(path).ok()?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            digest: hasher.finalize().into(),
        })
    }
}

/// What [`undo_placement`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undone {
    /// The placement wrote nothing, so there was nothing to take back.
    Nothing,
    /// The placed file was removed, and the older copy, if one was moved aside, put back.
    Removed,
    /// The placed file changed since, or is gone, or the older copy could not be put
    /// back: everything stays where it is.
    Kept(String),
}

/// Takes back a placement nobody used: removes the file it wrote, only while that file is
/// the same bytes with the same length and time, and puts back the copy it moved aside.
/// Never removes anything else.
pub fn undo_placement(placement: &Placement) -> Undone {
    let Some(wrote) = &placement.wrote else {
        return Undone::Nothing;
    };
    let is_file = |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file());
    // The placed file may be the last copy left.
    if !is_file(&placement.source) {
        return Undone::Kept(format!("{} is gone", placement.source.display()));
    }
    if let Some(aside) = &placement.moved_aside
        && !is_file(aside)
    {
        return Undone::Kept(format!("{} is gone", aside.display()));
    }
    if let Err(why) = remove_if_unchanged(&placement.path, wrote) {
        return Undone::Kept(why);
    }
    if let Some(aside) = &placement.moved_aside
        && let Err(err) = put_back(aside, &placement.path)
    {
        return Undone::Kept(format!("could not put back {}: {err}", aside.display()));
    }
    Undone::Removed
}

/// Moves `from` to `to` unless something is at `to`, which stays as it is.
fn put_back(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

/// Removes `path` while it is still the file `stamp` describes. The file is first moved
/// out of the way and stamped again there, so a write that lands while it is checked is
/// not lost: the file then goes back.
fn remove_if_unchanged(path: &Path, stamp: &FileStamp) -> Result<(), String> {
    if FileStamp::of(path).as_ref() != Some(stamp) {
        return Err(format!("{} changed since", path.display()));
    }
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".vapor-removing-{}", std::process::id()));
    let aside = PathBuf::from(aside);
    fs::rename(path, &aside).map_err(|e| format!("could not remove {}: {e}", path.display()))?;
    if FileStamp::of(&aside).as_ref() != Some(stamp) {
        return Err(match put_back(&aside, path) {
            Ok(()) => format!("{} changed as it was removed", path.display()),
            Err(err) => format!(
                "{} changed as it was removed, and stays at {}: {err}",
                path.display(),
                aside.display()
            ),
        });
    }
    fs::remove_file(&aside).map_err(|e| format!("could not remove {}: {e}", aside.display()))
}

/// Removes the copy `copy` the client made in `profile` of conversation `original` (the
/// file Vapor placed there for it) when Vapor answered its copy question and then stopped
/// it at `ended`. Only a copy that carries the original's last record, that nothing wrote
/// to after `ended`, and that stays the same while it is removed goes; anything else stays,
/// and the reason is returned.
pub fn remove_unused_copy(
    profile: &Path,
    cwd: &str,
    original: &str,
    copy: &str,
    ended: SystemTime,
) -> Result<(), String> {
    let path = conversation_path(profile, cwd, copy);
    let stamp = FileStamp::of(&path).ok_or_else(|| format!("{} is gone", path.display()))?;
    if stamp.modified > ended {
        return Err(format!(
            "{} was written after its client stopped",
            path.display()
        ));
    }
    // The copy is the original's and nothing more: Claude Code keeps the ids (`uuid`) of
    // the records it copies, though it may leave out a few, and adds records without one.
    // Nearly all of the original's ids must be in the copy, and every id in the copy must
    // be the original's: a record of its own is a turn someone took on it.
    let ids = |text: &str| -> std::collections::BTreeSet<String> {
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|record| record["uuid"].as_str().map(str::to_owned))
            .collect()
    };
    let theirs = fs::read_to_string(conversation_path(profile, cwd, original))
        .map(|text| ids(&text))
        .unwrap_or_default();
    if theirs.is_empty() {
        return Err(format!("{original} has no record to match its copy by"));
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let body = text.split_once('\n').map_or("", |(_, rest)| rest);
    let ours = ids(body);
    if !ours.is_subset(&theirs) {
        return Err(format!("{} has records of its own", path.display()));
    }
    if ours.len() * 10 < theirs.len() * 9 {
        return Err(format!("{} is not a copy of {original}", path.display()));
    }
    remove_if_unchanged(&path, &stamp)
}

/// Makes conversation `id`, last written under `source` (an account's config dir), resumable
/// under `target`, so `claude --resume <id>` finds it on whichever account the session
/// leases. Never loses a transcript: a copy already under `target` that is at least as new
/// stays as it is, and another one is kept beside it (`<id>.jsonl.before-resume-<secs>`)
/// before the newer one replaces it.
pub fn place_conversation(
    source: &Path,
    target: &Path,
    cwd: &str,
    id: &str,
    now_secs: u64,
) -> Result<Placement, String> {
    if !is_conversation_id(id) {
        return Err(format!("`{id}` is not a Claude conversation id"));
    }
    let from = conversation_path(source, cwd, id);
    let to = conversation_path(target, cwd, id);
    let modified = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| m.modified().unwrap_or(SystemTime::UNIX_EPOCH))
    };
    let (have, want) = (modified(&to), modified(&from));
    if have.is_none() && want.is_none() {
        return Err(format!(
            "conversation {id} was not found at {}",
            from.display()
        ));
    }
    // A client that only opened the copy can have written to it after the last message came to
    // the original. When one can't be read, the time decides. Logins can share their
    // conversations through a link, and then both paths lead to the one file.
    let last = branches::last_message;
    let newer = |had| last(source, &from).is_some_and(|newest| had < newest);
    let lacks = last(target, &to).is_some_and(newer);
    if have >= want && !lacks {
        return Ok(Placement {
            path: to,
            wrote: None,
            moved_aside: None,
            source: from,
        });
    }
    replace_file(&from, &to, id, now_secs)
}

/// Copies the file `from` of conversation `id` to `to`. What was there stays beside it.
pub(crate) fn replace_file(
    from: &Path,
    to: &Path,
    id: &str,
    now_secs: u64,
) -> Result<Placement, String> {
    let mut placement = Placement {
        path: to.to_owned(),
        wrote: None,
        moved_aside: None,
        source: from.to_owned(),
    };
    if to.symlink_metadata().is_ok_and(|had| had.is_file()) {
        let mut kept = to.as_os_str().to_owned();
        kept.push(format!(".before-resume-{now_secs}"));
        let kept = PathBuf::from(kept);
        fs::rename(to, &kept).map_err(|e| format!("could not keep {}: {e}", to.display()))?;
        placement.moved_aside = Some(kept);
    }
    if let Err(err) = stage_file_atomic(from, to) {
        // The older copy goes back where it was.
        if let Some(kept) = &placement.moved_aside {
            let _ = put_back(kept, to);
        }
        return Err(format!("could not copy conversation {id}: {err}"));
    }
    placement.wrote = FileStamp::of(to);
    Ok(placement)
}

/// Kind of background work a Claude client started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BackgroundWorkKind {
    Shell,
    Agent,
    Workflow,
    Monitor,
}

/// Background work a Claude client started: a shell (`Bash` with `run_in_background`),
/// an agent (`Agent`/`Task`), a `Workflow`, or a `Monitor`, by the id the client gave it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BackgroundWork {
    pub kind: BackgroundWorkKind,
    pub id: String,
    pub name: Option<String>,
    pub run_id: Option<String>,
}

impl BackgroundWork {
    /// Another agent, or a script that starts agents. Its result belongs to what was asked.
    pub(crate) fn is_agent(&self) -> bool {
        matches!(
            self.kind,
            BackgroundWorkKind::Agent | BackgroundWorkKind::Workflow
        )
    }
}

/// The most background work a handoff names.
const MAX_BACKGROUND: usize = 20;

/// Minimum length of a base64 media string replaced during handoff transcript reads and
/// staging. Shorter strings are left verbatim.
const MIN_STRIPPED_BASE64_LEN: usize = 256;

/// Strips large base64 media payloads (such as `"source":{"data":"..."}` and
/// `"toolUseResult":{"file":{"base64":"..."}}`) from a single Claude JSONL line while
/// keeping valid JSON and all surrounding metadata (`media_type`, `filePath`, tool IDs,
/// and text turns) intact.
///
/// Returns a borrowed slice without allocation when the line contains no base64 marker.
pub fn strip_media_from_jsonl_line(line: &str) -> Cow<'_, str> {
    if !line.contains("base64") {
        return Cow::Borrowed(line);
    }

    let bytes = line.as_bytes();
    let mut out: Option<String> = None;
    let mut copied_up_to = 0usize;
    let mut i = 0usize;
    let mut last_key_is_media = false;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                let Some(end) = scan_json_string_end(bytes, start) else {
                    // Malformed JSON string; leave the line untouched.
                    return Cow::Borrowed(line);
                };
                let inner = &line[start + 1..end];
                let mut next = end + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                if next < bytes.len() && bytes[next] == b':' {
                    last_key_is_media = matches!(inner, "data" | "base64");
                    i = next + 1;
                    continue;
                }
                if last_key_is_media && is_strip_worthy_base64(inner) {
                    let buf =
                        out.get_or_insert_with(|| String::with_capacity(line.len().min(4096)));
                    buf.push_str(&line[copied_up_to..=start]);
                    use std::fmt::Write as _;
                    let _ = write!(buf, "[omitted media: {} base64 chars]", inner.len());
                    buf.push('"');
                    copied_up_to = end + 1;
                }
                last_key_is_media = false;
                i = end + 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
            }
            _ => {
                last_key_is_media = false;
                i += 1;
            }
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&line[copied_up_to..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(line),
    }
}

/// Returns the byte index of the closing `"` for a JSON string starting at `open_quote`.
fn scan_json_string_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut i = open_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = i.checked_add(2)?,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn is_strip_worthy_base64(inner: &str) -> bool {
    let payload = if let Some(rest) = inner.strip_prefix("data:") {
        let Some((_, data)) = rest.split_once(";base64,") else {
            return false;
        };
        data
    } else {
        inner
    };
    payload.len() >= MIN_STRIPPED_BASE64_LEN
        && payload
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

/// Claude Code internal telemetry and bookkeeping record types that carry no user turns,
/// assistant replies, pending forms, or background work notifications.
fn is_handoff_telemetry_type(ty: &str) -> bool {
    matches!(
        ty,
        "api-request"
            | "api-request-blob"
            | "api-request-shape"
            | "api-request-route"
            | "data-flow-records"
            | "call-started"
            | "file-history-snapshot"
            | "file-history-delta"
            | "session-owner"
            | "last-prompt"
            | "ai-title"
            | "custom-title"
            | "permission-mode"
            | "agent-name"
            | "mode"
            | "atis-latch"
            | "cost-state"
            | "derived-from"
            | "tools-used"
            | "progress"
    )
}

/// The row in which `completed_turn` keeps what the client holds at the end of the other rows:
/// the work that is running, and the messages that wait.
pub(crate) const HELD_ROW: &str = "vapor-held";

#[derive(Default)]
pub(crate) struct BackgroundTracker {
    asked: std::collections::HashMap<String, BackgroundWorkKind>,
    started: Vec<BackgroundWork>,
    ended: std::collections::HashSet<String>,
    /// Agents that their login refused, until the conversation gets an answer again.
    refused: Vec<String>,
}

impl BackgroundTracker {
    pub(crate) fn observe(&mut self, record: &Value) {
        if record["type"] == HELD_ROW {
            for job in record["jobs"].as_array().into_iter().flatten() {
                if let Ok(work) = serde::Deserialize::deserialize(job) {
                    self.start(work);
                }
            }
            return;
        }
        // The model that gave this answer has seen the notices before it, and decided.
        if record["type"] == "assistant"
            && main_record(record)
            && record["isApiErrorMessage"] != true
            && record["message"]["model"] != "<synthetic>"
        {
            self.refused.clear();
        }
        let (note, result) = (&record["attachment"], &record["toolUseResult"]);
        // Some work ends without a notice of its own: the agent stopped it, or the client
        // lists it as done after it compacted the conversation.
        if let Some(id) = result["task_id"].as_str()
            && !result["task_type"].is_null()
        {
            self.end(id);
        }
        // A message wakes an agent up that had ended.
        if let Some(id) = result["resumedAgentId"].as_str() {
            self.ended.remove(id);
            self.start(BackgroundWork {
                kind: BackgroundWorkKind::Agent,
                id: id.to_owned(),
                name: None,
                run_id: None,
            });
        }
        if let Some(id) = note["taskId"].as_str()
            && has_ended(note["status"].as_str())
        {
            self.end(id);
        }
        let content = &record["message"]["content"];
        let mut texts: Vec<&str> = [content, &record["content"], &note["prompt"]]
            .into_iter()
            .filter_map(Value::as_str)
            .collect();
        for block in content.as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("tool_use") => {
                    let input = &block["input"];
                    let name = block["name"].as_str().unwrap_or_default();
                    let kind = match name {
                        "Agent" | "Task" => Some(BackgroundWorkKind::Agent),
                        "Workflow" => Some(BackgroundWorkKind::Workflow),
                        "Monitor" => Some(BackgroundWorkKind::Monitor),
                        "Bash" if input["run_in_background"] == true => {
                            Some(BackgroundWorkKind::Shell)
                        }
                        _ => None,
                    };
                    if let (Some(kind), Some(id)) = (kind, block["id"].as_str()) {
                        self.asked.insert(id.to_owned(), kind);
                    }
                }
                Some("tool_result") => {
                    let Some(kind) = block["tool_use_id"]
                        .as_str()
                        .and_then(|call| self.asked.remove(call))
                    else {
                        continue;
                    };
                    let launched = match kind {
                        BackgroundWorkKind::Agent => result["agentId"]
                            .as_str()
                            .filter(|_| result["status"] == "async_launched"),
                        BackgroundWorkKind::Shell => result["backgroundTaskId"].as_str(),
                        BackgroundWorkKind::Workflow => result["taskId"]
                            .as_str()
                            .filter(|_| result["status"] == "async_launched"),
                        BackgroundWorkKind::Monitor => result["taskId"].as_str(),
                    };
                    if let Some(work_id) = launched {
                        let (name, run_id) = if kind == BackgroundWorkKind::Workflow {
                            (
                                result["workflowName"].as_str().map(str::to_owned),
                                result["runId"].as_str().map(str::to_owned),
                            )
                        } else {
                            (None, None)
                        };
                        self.start(BackgroundWork {
                            kind,
                            id: work_id.to_owned(),
                            name,
                            run_id,
                        });
                    }
                }
                Some("text") => texts.extend(block["text"].as_str()),
                _ => {}
            }
        }
        for text in texts {
            for note in text.split("<task-notification>").skip(1) {
                let note = note
                    .split_once("</task-notification>")
                    .map_or(note, |(body, _)| body);
                let field = |tag: &str| {
                    note.split_once(&format!("<{tag}>"))
                        .and_then(|(_, rest)| rest.split_once(&format!("</{tag}>")))
                        .map(|(value, _)| value.trim())
                };
                let monitor_expired =
                    field("event").is_some_and(|event| event.contains("Monitor expired"));
                if has_ended(field("status")) || monitor_expired {
                    // A client that opens a conversation again names all the shells that ended
                    // with the earlier one in a single notice.
                    let ids = note.split("<status>").next().unwrap_or_default();
                    let refused = field("status") == Some("failed")
                        && field("summary").is_some_and(login_refused);
                    for id in ids.split("<task-id>").skip(1) {
                        let id = id.split('<').next().unwrap_or_default().trim();
                        self.end(id);
                        self.refused.retain(|agent| agent != id);
                        if refused {
                            self.refused.push(id.to_owned());
                        }
                    }
                }
            }
        }
    }

    fn start(&mut self, work: BackgroundWork) {
        if !self.ended.contains(&work.id) && self.started.iter().all(|w| w.id != work.id) {
            self.refused.retain(|agent| *agent != work.id);
            self.started.push(work);
        }
    }

    // The notice of a quick end can come before the row that says the work started.
    fn end(&mut self, id: &str) {
        self.started.retain(|work| work.id != id);
        self.ended.insert(id.to_owned());
    }

    pub(crate) fn has_ended(&self, id: &str) -> bool {
        self.ended.contains(id)
    }

    pub(crate) fn ended(&self) -> impl Iterator<Item = &str> {
        self.ended.iter().map(String::as_str)
    }

    /// The newest work that has not ended, oldest first.
    pub(crate) fn running(&self) -> &[BackgroundWork] {
        &self.started[self.started.len().saturating_sub(MAX_BACKGROUND)..]
    }

    /// The newest agents that the login refused, oldest first.
    fn refused(&self) -> &[String] {
        &self.refused[self.refused.len().saturating_sub(MAX_BACKGROUND)..]
    }

    /// What a client of another provider is told about the work that ended with this one. It has
    /// neither the work nor the tools to resume it. The words of a task stay in the transcript,
    /// because a typed line counts as the person's.
    fn note_elsewhere(&self, transcript: Option<&str>) -> Option<String> {
        let ids = (self.running().iter().map(|work| &work.id))
            .chain(self.refused())
            .filter(|id| is_safe_work_token(id))
            .map(|id| format!("`{id}`"))
            .collect::<Vec<_>>();
        let read = transcript
            .map(vapor_core::typed_input::quote_path)
            .map(|path| format!("Find each task by its ID in {path}. "))
            .unwrap_or_default();
        (!ids.is_empty()).then(|| {
            format!(
                "Claude Code's background work ended unfinished, and this client can't resume it: {}. {read}Check what it finished, and do the rest here.",
                ids.join(", ")
            )
        })
    }

    /// What the next Claude Code is told about the work that ended with this one. Claude Code
    /// tells the model to wait with a refused agent until the reset, which the next login doesn't
    /// need.
    fn note(&self) -> Option<String> {
        let refused = self
            .refused()
            .iter()
            .filter(|id| is_safe_work_token(id))
            .map(|id| format!("`{id}`"))
            .collect::<Vec<_>>();
        let refused = (!refused.is_empty()).then(|| {
            format!(
                "The previous login refused these background agents: {}. This login accepts requests, so continue each with SendMessage, where available, instead of waiting for a reset.",
                refused.join(", ")
            )
        });
        let notes: Vec<_> = background_note(self.running())
            .into_iter()
            .chain(refused)
            .collect();
        (!notes.is_empty()).then(|| notes.join(" "))
    }
}

/// Whether the notice of a failed agent says that its login was refused. It ends with the kind
/// that Claude Code also gives a failed request of the conversation itself.
fn login_refused(summary: &str) -> bool {
    summary
        .rsplit_once("(error type ")
        .is_some_and(|(_, rest)| {
            let kind = rest.split([',', ')']).next().unwrap_or_default();
            matches!(
                kind,
                "rate_limit" | "authentication_failed" | "oauth_org_not_allowed"
            )
        })
}

fn has_ended(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "failed" | "killed" | "stopped" | "expired")
    )
}

/// Background shells, agents, workflows, and monitors a Claude transcript started that had
/// not finished by its end: each confirmed launch with no later `<task-notification>` that
/// says it completed, failed, stopped, or expired. The next client gets the IDs so it can
/// check what happened before restarting or resuming. Reads only the tool calls' kind and ids.
pub fn interrupted_background(jsonl: &str) -> Vec<BackgroundWork> {
    let mut tracker = BackgroundTracker::default();
    for line in jsonl.lines() {
        let stripped = strip_media_from_jsonl_line(line);
        if let Ok(record) = serde_json::from_str::<Value>(&stripped) {
            tracker.observe(&record);
        }
    }
    tracker.running().to_vec()
}

fn is_safe_work_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// What the next client is told about background work the replaced one ran, if any ran.
pub fn background_note(work: &[BackgroundWork]) -> Option<String> {
    let ids_for = |kind| {
        work.iter()
            .filter(|w| w.kind == kind && is_safe_work_token(&w.id))
            .map(|w| format!("`{}`", w.id))
            .collect::<Vec<_>>()
    };
    let shells = ids_for(BackgroundWorkKind::Shell);
    let agents = ids_for(BackgroundWorkKind::Agent);
    let monitors = ids_for(BackgroundWorkKind::Monitor);
    let workflows = work
        .iter()
        .filter(|w| w.kind == BackgroundWorkKind::Workflow)
        .filter_map(|w| {
            let name = w.name.as_deref().filter(|s| is_safe_work_token(s));
            let run_id = w.run_id.as_deref().filter(|s| is_safe_work_token(s));
            let id = is_safe_work_token(&w.id).then_some(w.id.as_str());
            match (name, run_id, id) {
                (Some(n), Some(r), _) => Some(format!("`{n}` (`{r}`)")),
                (Some(n), None, Some(i)) => Some(format!("`{n}` (`{i}`)")),
                (None, Some(r), _) => Some(format!("`{r}`")),
                (None, None, Some(i)) => Some(format!("`{i}`")),
                (Some(n), None, None) => Some(format!("`{n}`")),
                (None, None, None) => None,
            }
        })
        .collect::<Vec<_>>();
    if agents.is_empty() && shells.is_empty() && workflows.is_empty() && monitors.is_empty() {
        return None;
    }
    let mut note =
        String::from("The previous client recorded background work without a completion result.");
    if !shells.is_empty() {
        note.push_str(&format!(
            " Background shells: {}. Check whether each is still running or finished before restarting it.",
            shells.join(", ")
        ));
    }
    if !agents.is_empty() {
        note.push_str(&format!(
            " Background agents: {}. Check what each finished before resuming it with SendMessage, where available.",
            agents.join(", ")
        ));
    }
    if !workflows.is_empty() {
        note.push_str(&format!(
            " Background workflows: {}. Relaunch each with its script and `resumeFromRunId`. Finished agents come from the saved results.",
            workflows.join(", ")
        ));
    }
    if !monitors.is_empty() {
        note.push_str(&format!(
            " Background monitors: {}. Check whether each watch still needs to be re-armed.",
            monitors.join(", ")
        ));
    }
    Some(note)
}

/// The folders beside a conversation's transcript that the conversation refers to by
/// name: its background agents' transcripts, the large tool outputs Claude Code kept out
/// of the transcript, and its workflow scripts and state.
const CONVERSATION_FOLDERS: [&str; 3] = ["subagents", "tool-results", "workflows"];

/// How deep [`carry_conversation_files`] follows folders inside one of
/// [`CONVERSATION_FOLDERS`].
const CARRY_DEPTH: usize = 16;

/// What [`carry_conversation_files`] did, counted in files.
pub use vapor_os::private_file::{StagedTreeCopy, TreeCopy as Carried};

/// Copies the files conversation `src_id` keeps beside its transcript under `src_profile`
/// (an account's config dir) to conversation `dst_id` under `dst_profile`, for a session in
/// `cwd`. A conversation resumed on another account, or copied by Claude Code to a new id,
/// gets only its transcript; without these files the resumed client cannot reach its
/// earlier background agents (`subagents/`) or the tool outputs it kept aside
/// (`tool-results/`).
///
/// Never overwrites or removes anything: a file the destination already has stays as it
/// is. Symlinks and special files are not followed or copied. Each file is written whole
/// under a private temporary name and then linked into place, so a reader never sees half
/// of one and a file that appears meanwhile is not replaced.
pub fn carry_conversation_files(
    src_profile: &Path,
    dst_profile: &Path,
    cwd: &str,
    src_id: &str,
    dst_id: &str,
) -> Result<Carried, String> {
    stage_conversation_files(src_profile, dst_profile, cwd, src_id, dst_id)
        .map(StagedTreeCopy::keep)
}

/// Copies auxiliary files until the caller accepts the launch or drops the copy.
pub fn stage_conversation_files(
    src_profile: &Path,
    dst_profile: &Path,
    cwd: &str,
    src_id: &str,
    dst_id: &str,
) -> Result<StagedTreeCopy, String> {
    for id in [src_id, dst_id] {
        if !is_conversation_id(id) {
            return Err(format!("`{id}` is not a Claude conversation id"));
        }
    }
    if src_profile == dst_profile && src_id == dst_id {
        return Ok(StagedTreeCopy::default());
    }
    let slug = slug_for_cwd(cwd);
    vapor_os::private_file::copy_subtrees(
        src_profile,
        dst_profile,
        &["projects", &slug, src_id],
        &["projects", &slug, dst_id],
        &CONVERSATION_FOLDERS,
        CARRY_DEPTH,
    )
    .map_err(|err| format!("could not carry conversation files: {err}"))
}

/// Extracts recent public user/assistant text turns from a Claude JSONL transcript.
pub fn extract_public_turns(jsonl: &str, max_turns: usize) -> Vec<PublicTurn> {
    public_history(jsonl, max_turns).finish().0
}

/// Keep the completion reader and the handoff index on the same message.
/// An explicit null is a streamed fragment. Older standalone messages can
/// omit the field, but anonymous progress lines must not replace a final.
pub(crate) fn final_message(row: &Value) -> bool {
    let message = &row["message"];
    match message.get("stop_reason") {
        Some(reason) => matches!(reason.as_str(), Some("end_turn" | "stop_sequence")),
        None => [&message["id"], &row["uuid"], &row["timestamp"]]
            .into_iter()
            .any(|v| v.as_str().is_some_and(|s| !s.is_empty())),
    }
}

// The handoff and the follow-up review must see the same public message.
// A worker or metadata row can appear between two fragments of one answer.
pub(crate) fn main_record(row: &Value) -> bool {
    row["isSidechain"] != true
        && row["agentId"].is_null()
        && row["isMeta"] != true
        && row["isCompactSummary"] != true
}

pub(crate) fn same_answer(id: Option<&str>, row: &Value) -> bool {
    row["type"] == "assistant" && id.is_some_and(|id| !id.is_empty() && row["message"]["id"] == id)
}

/// Claude can put the end marker on a row with no text at all. Read the
/// marker from the newest part, but never let it erase an earlier tool call.
#[derive(Default)]
pub(crate) struct AssistantMessage {
    text: String,
    blocked: bool,
    complete: bool,
}

impl AssistantMessage {
    pub fn append(&mut self, row: &Value) {
        self.blocked |= blocks_answer(row);
        self.complete = !self.blocked && final_message(row);
        if let Some(turn) = parse_claude_turn(row).filter(|t| t.role == "assistant") {
            if !self.text.is_empty() {
                self.text.push('\n');
            }
            self.text.push_str(&turn.text);
        }
    }

    pub fn final_text(self) -> Option<String> {
        (self.complete && !self.text.is_empty()).then_some(self.text)
    }

    fn flush(&mut self, turns: &mut HandoffHistory) {
        let value = std::mem::take(self);
        if !value.text.is_empty() {
            turns.push(
                PublicTurn {
                    role: "assistant".into(),
                    text: value.text,
                },
                value.complete,
            );
        } else if value.complete {
            turns.close();
        }
    }
}

pub(crate) fn blocks_answer(row: &Value) -> bool {
    row["isApiErrorMessage"] == true || row["message"]["model"] == "<synthetic>" || uses_tool(row)
}

fn uses_tool(row: &Value) -> bool {
    row["message"]["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"))
}

struct PublicHistoryTracker {
    turns: HandoffHistory,
    copied: bool,
    partial: AssistantMessage,
    forms: ClaudeForms,
    id: Option<String>,
    inbox: Inbox,
}

impl PublicHistoryTracker {
    fn new(max_turns: usize) -> Self {
        Self {
            turns: HandoffHistory::new(max_turns),
            copied: false,
            partial: AssistantMessage::default(),
            forms: ClaudeForms::default(),
            id: None,
            inbox: Inbox::default(),
        }
    }

    fn observe(&mut self, val: &Value) {
        let arrived = arrived(val).is_some();
        if !arrived && !main_record(val) {
            return;
        }
        let turn = parse_claude_turn(val);
        // [limit.other-client] Claude copies earlier exchanges into a branch.
        // Flush its parent's last answer before starting the branch's own history.
        if turn.is_some() {
            let copied = val["forkedFrom"]["sessionId"].is_string();
            if self.copied && !copied {
                self.end_message();
                self.turns.begin_branch();
            }
            self.copied = copied;
        }
        let speaks = val["type"] == "assistant";
        if speaks && !same_answer(self.id.as_deref(), val) {
            self.end_message();
            self.id = val["message"]["id"].as_str().map(str::to_owned);
        } else if !speaks && (arrived || turn.is_some() || val["type"] == "user") {
            // Any other row can stand between two parts of one answer.
            self.end_message();
        }
        let idle = !self.turns.has_open_request();
        for given in self.inbox.observe(val) {
            // Where nothing was left to do, what the agent was given is its task.
            if idle {
                self.asked(given);
            }
        }
        if arrived {
            return;
        }
        self.turns.add_replies(self.forms.observe(val));
        if speaks {
            self.partial.append(val);
            if uses_tool(val) {
                self.turns.ran_tool();
            }
        } else if let Some(turn) = turn {
            self.turns.push(turn, final_message(val));
        }
    }

    fn asked(&mut self, text: String) {
        let role = "user".into();
        self.turns.push(PublicTurn { role, text }, false);
    }

    fn end_message(&mut self) {
        self.partial.flush(&mut self.turns);
        self.id = None;
    }

    fn finish(mut self) -> (HandoffHistory, bool) {
        self.end_message();
        // The next client gets what the person typed as messages of their own.
        let unanswered = std::mem::take(&mut self.inbox).unanswered();
        for message in unanswered.into_iter().filter(|message| !message.typed) {
            self.asked(message.text);
        }
        let pending = self.forms.pending();
        self.turns.add_replies(self.forms.replies.take());
        (self.turns, pending)
    }
}

/// Text attached to a tool result is tool context. Treating it as a request can hide an
/// unresolved question or reset the retry cap.
fn has_result(content: &Value) -> bool {
    (content.as_array()).is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
}

fn public_history(jsonl: &str, max_turns: usize) -> HandoffHistory {
    let mut tracker = PublicHistoryTracker::new(max_turns);
    for line in jsonl.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let stripped = strip_media_from_jsonl_line(line);
        let val = serde_json::from_str::<Value>(&stripped).unwrap_or(Value::Null);
        tracker.observe(&val);
    }
    tracker.finish().0
}

/// A legacy exchange may only say that the dialog closed. A structured
/// question requires each answer before the next automatic review.
#[derive(Default)]
struct ClaudeForms {
    calls: std::collections::HashMap<(Option<String>, String), Option<crate::questions::Form>>,
    replies: crate::questions::Replies<(Option<String>, String)>,
    unknown: bool,
}

impl ClaudeForms {
    fn observe(&mut self, row: &Value) -> Vec<PublicTurn> {
        let blocks = row["message"]["content"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let key = |id: &str| (row["sessionId"].as_str().map(str::to_owned), id.to_owned());
        if row["type"] == "assistant" {
            for block in blocks {
                if block["type"] != "tool_use"
                    || !matches!(
                        block["name"].as_str(),
                        Some("AskUserQuestion" | "ExitPlanMode")
                    )
                {
                    continue;
                }
                let Some(id) = block["id"].as_str().filter(|s| !s.trim().is_empty()) else {
                    self.unknown = true;
                    continue;
                };
                let input = &block["input"];
                if ![row, &row["message"], block, input]
                    .into_iter()
                    .all(crate::questions::available)
                {
                    self.replies.withhold(key(id));
                    continue;
                }
                let form = if let Some(items) = input.get("questions") {
                    let Some(form) = crate::questions::Form::read(items, "question") else {
                        self.replies.withhold(key(id));
                        continue;
                    };
                    Some(form)
                } else {
                    None
                };
                match self.calls.entry(key(id)) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(form);
                    }
                    std::collections::hash_map::Entry::Occupied(e) => {
                        let same = match (e.get(), &form) {
                            (Some(old), Some(new)) => old.same_questions(new),
                            (None, None) => true,
                            _ => false,
                        };
                        if !same {
                            self.replies.withhold(e.key().clone());
                        }
                    }
                }
            }
        } else if row["type"] == "user"
            && (self.unknown || !self.calls.is_empty() || self.replies.blocked())
        {
            if request_text(row)
                .is_some_and(|text| !vapor_core::followup::is_vapor_automated_prompt(&text))
            {
                return std::mem::take(self).replies.take();
            }
            let results = blocks.iter().filter(|b| b["type"] == "tool_result");
            let single = results.clone().take(2).count() == 1;
            for block in results {
                let Some(id) = block["tool_use_id"].as_str() else {
                    continue;
                };
                let key = key(id);
                let result = &row["toolUseResult"];
                if !self.calls.contains_key(&key) {
                    continue;
                }
                if ![row, &row["message"], block, result]
                    .into_iter()
                    .all(crate::questions::successful)
                {
                    self.replies.withhold(key);
                    continue;
                }
                match self.calls.get_mut(&key) {
                    Some(Some(form)) => {
                        // The structured result lives on the row. It cannot be
                        // attributed to any one of several result blocks.
                        if single {
                            self.replies.answer(
                                key,
                                form,
                                result,
                                crate::questions::Format::Claude,
                            );
                        }
                    }
                    Some(None)
                        if extract_text_content(&block["content"])
                            .is_some_and(|s| !s.trim().is_empty()) =>
                    {
                        self.calls.remove(&key);
                    }
                    _ => {}
                }
            }
        }
        Vec::new()
    }

    fn pending(&self) -> bool {
        self.unknown
            || self.replies.blocked()
            || self
                .calls
                .values()
                .any(|f| f.as_ref().is_none_or(crate::questions::Form::pending))
    }
}

pub(crate) fn question_context(jsonl: &str) -> (bool, Vec<PublicTurn>) {
    if !jsonl.contains("AskUserQuestion") && !jsonl.contains("ExitPlanMode") {
        return (false, Vec::new());
    }
    let mut forms = ClaudeForms::default();
    for line in jsonl.lines() {
        if let Ok(row) = serde_json::from_str::<Value>(line)
            && main_record(&row)
        {
            forms.observe(&row);
        }
    }
    (forms.pending(), forms.replies.take())
}

pub(crate) fn question_pending(jsonl: &str) -> bool {
    question_context(jsonl).0
}

/// What the person or Vapor asked in this row.
pub(crate) fn request_text(row: &Value) -> Option<String> {
    let turn = parse_claude_turn(row)?;
    (turn.role == "user").then_some(turn.text)
}

pub(crate) fn parse_claude_turn(val: &Value) -> Option<PublicTurn> {
    parse_turn(val, str::trim)
}

pub(crate) fn recent_turn(val: &Value) -> Option<PublicTurn> {
    parse_turn(val, str::trim_end)
}

fn parse_turn(val: &Value, assistant: fn(&str) -> &str) -> Option<PublicTurn> {
    let msg = val.get("message").unwrap_or(val);
    // A worker's reply or Claude's own refusal is not the final answer.
    if !main_record(val)
        || val["isApiErrorMessage"] == true
        || val["type"] == "api-request-blob"
        || msg["model"] == "<synthetic>"
    {
        return None;
    }
    let queued = &val["attachment"];
    let role = msg
        .get("role")
        .or_else(|| val.get("type"))
        .and_then(Value::as_str)?;
    let (role, content) = match role {
        "user" | "assistant" => (role, msg.get("content")?),
        // What the person typed while the agent worked has no other row.
        "attachment"
            if queued["type"] == "queued_command"
                && queued["commandMode"] == "prompt"
                && queued["isMeta"] != true
                && matches!(queued["origin"]["kind"].as_str(), None | Some("human")) =>
        {
            ("user", &queued["prompt"])
        }
        _ => return None,
    };
    if role == "user" && has_result(content) {
        return None;
    }
    let text = if role == "assistant" {
        text_blocks(content, assistant)
    } else {
        extract_text_content(content)
    }?;
    if text.is_empty()
        || (role == "user" && crate::completed_turn::is_claude_synthetic_user_text(&text))
    {
        return None;
    }

    Some(PublicTurn {
        role: role.to_string(),
        text,
    })
}

pub(crate) fn extract_text_content(content: &Value) -> Option<String> {
    text_blocks(content, str::trim)
}

fn text_blocks(content: &Value, trim: fn(&str) -> &str) -> Option<String> {
    crate::message_text(
        content,
        |kind| matches!(kind, "text" | "input_text" | "output_text"),
        |text| {
            let text = trim(text);
            (!text.is_empty()).then_some(text)
        },
    )
}

/// Set the workflow notice for supervised launches while honoring an owner's
/// settings file or inline override. All other tool decisions stay with Claude.
///
/// Only a file that turns the notice back on (or cannot be read) holds the setting back.
/// A file that already skips it agrees with the setting, and Claude may not read that file
/// at all: the cwd-ancestor `~/.claude/settings.json` of a session in the home folder, run
/// under another account's `CLAUDE_CONFIG_DIR`, is neither its user nor its project
/// settings. Leaving the setting off for it put a replacement session on 2026-12-07 in
/// front of the workflow question after a rotation, with nobody there to answer.
fn add_workflow_setting(argv: &mut Vec<String>, account: &AccountRecord, cwd: &str) {
    let login = login_folder(account)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")));
    let mut files = crate::claude_settings::files(login, Path::new(cwd)).into_iter();
    if !files.any(owns_workflow_setting) {
        crate::claude_settings::put(argv, "skipWorkflowUsageWarning", true.into());
    }
}

fn owns_workflow_setting(path: PathBuf) -> bool {
    use serde::Deserialize;
    use std::io::Read;
    #[derive(Deserialize)]
    struct Consent {
        #[serde(rename = "skipWorkflowUsageWarning")]
        decision: Option<bool>,
    }
    match fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Ok(m) if m.is_file() && m.len() <= 256 * 1024 => {}
        _ => return true,
    }
    fs::File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Consent>(file.take(256 * 1024 + 1)).ok())
        .is_none_or(|value| value.decision == Some(false))
}
impl ProviderAdapter for ClaudeAdapter {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Claude
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        cwd: &str,
        model: Option<&str>,
        extra_args: &[String],
    ) -> Result<SpawnSpec, String> {
        if account.provider != ProviderKind::Claude {
            return Err(format!(
                "ClaudeAdapter cannot spawn harness `{}` with provider `{}`",
                account.id.0,
                account.provider.as_str()
            ));
        }

        let mut argv = Vec::new();
        if let Some(model_id) = model.map(str::trim).filter(|m| !m.is_empty()) {
            argv.push("--model".to_string());
            argv.push(model_id.to_string());
        }
        argv.extend(extra_args.iter().cloned());
        add_workflow_setting(&mut argv, account, cwd);

        // Whoever starts the client removes the variable first, because the shell's own can
        // name the folder of another login.
        let mut env = Vec::new();
        if let Some(folder) = login_folder(account)
            && let Some(name) =
                crate::claude_auth::folder_to_name(crate::claude_auth::bin(), &folder)
        {
            env.push((
                "CLAUDE_CONFIG_DIR".to_string(),
                name.to_string_lossy().into_owned(),
            ));
        }

        Ok(SpawnSpec {
            program: crate::program(ProviderKind::Claude),
            argv,
            env,
            cwd: cwd.to_string(),
            initial_prompt_via_queue: true,
        })
    }

    fn build_handoff(
        &self,
        session_id: &SessionId,
        cwd: &str,
        source_account: &AccountRecord,
        target_account: &AccountRecord,
        screen_tail: &str,
        handoff_dir: &Path,
    ) -> Result<HandoffBundle, String> {
        let path = source_account
            .config_dir
            .as_deref()
            .filter(|d| !d.is_empty())
            .and_then(|dir| find_latest_transcript(Path::new(dir), cwd));
        Self::build_session_handoff(
            session_id,
            cwd,
            source_account,
            target_account,
            screen_tail,
            handoff_dir,
            HandoffSource {
                path: path.as_deref(),
                action: HandoffAction::Resume,
                previous: None,
            },
        )
    }
}

struct ScannedTranscript {
    history: HandoffHistory,
    pending_question: bool,
    background: BackgroundTracker,
}

/// Streams a Claude JSONL transcript once: strips base64 media payloads before JSON
/// parsing, skips internal telemetry records, computes public turns / pending questions /
/// unfinished background work, and optionally writes the media-free, slimmed transcript
/// atomically to `staged_dst`.
fn scan_and_stage_transcript(
    src_transcript: &Path,
    staged_dst: Option<&Path>,
    max_turns: usize,
) -> Result<ScannedTranscript, String> {
    let src_meta = fs::symlink_metadata(src_transcript)
        .map_err(|_| "Could not read the active Claude conversation.".to_owned())?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
        return Err("Could not read the active Claude conversation.".to_owned());
    }
    let file = vapor_os::private_file::open_regular(src_transcript)
        .map_err(|_| "Could not read the active Claude conversation.".to_owned())?;

    #[derive(serde::Deserialize)]
    struct RowType<'a> {
        #[serde(rename = "type")]
        ty: Option<&'a str>,
    }

    let run =
        |mut staged: Option<&mut BufWriter<&mut fs::File>>| -> Result<ScannedTranscript, String> {
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            let mut history = PublicHistoryTracker::new(max_turns);
            let mut background = BackgroundTracker::default();
            loop {
                line.clear();
                let read = reader
                    .read_until(b'\n', &mut line)
                    .map_err(|_| "Could not read the active Claude conversation.".to_owned())?;
                if read == 0 {
                    break;
                }
                // One damaged letter must not cost the conversation around it.
                let text = String::from_utf8_lossy(&line);
                let trimmed = text.trim_end_matches(['\r', '\n']);
                if trimmed.trim().is_empty() {
                    continue;
                }
                if serde_json::from_str::<RowType<'_>>(trimmed)
                    .ok()
                    .and_then(|row| row.ty)
                    .is_some_and(is_handoff_telemetry_type)
                {
                    continue;
                }
                let stripped = strip_media_from_jsonl_line(trimmed);
                let parsed = serde_json::from_str::<Value>(&stripped).ok();
                if let Some(writer) = staged.as_mut() {
                    writer
                        .write_all(stripped.as_bytes())
                        .and_then(|()| writer.write_all(b"\n"))
                        .map_err(|err| format!("failed to stage Claude transcript: {err}"))?;
                }
                if let Some(val) = parsed {
                    history.observe(&val);
                    background.observe(&val);
                }
            }
            if let Some(writer) = staged.as_mut() {
                writer
                    .flush()
                    .map_err(|err| format!("failed to stage Claude transcript: {err}"))?;
            }
            let (history, pending_question) = history.finish();
            Ok(ScannedTranscript {
                history,
                pending_question,
                background,
            })
        };

    if let Some(dst) = staged_dst {
        let mut scan_err = None;
        let stage_res = stage_atomic_with(dst, |tmp_file| {
            let mut writer = BufWriter::new(tmp_file);
            match run(Some(&mut writer)) {
                Ok(out) => Ok(out),
                Err(err) => {
                    scan_err = Some(err);
                    Err(std::io::Error::other("transcript scan failed"))
                }
            }
        });
        if let Some(err) = scan_err {
            return Err(err);
        }
        stage_res.map_err(|err| format!("failed to stage Claude transcript: {err}"))
    } else {
        run(None)
    }
}

pub(crate) fn interrupted_history(path: &Path) -> Option<HandoffHistory> {
    let scan = scan_and_stage_transcript(path, None, MAX_RECENT_TURNS).ok()?;
    (!scan.pending_question && scan.background.note().is_none()).then_some(scan.history)
}

impl ClaudeAdapter {
    /// Stage only the transcript identified by the live wrapper.
    pub fn build_session_handoff(
        session_id: &SessionId,
        cwd: &str,
        source_account: &AccountRecord,
        target_account: &AccountRecord,
        screen_tail: &str,
        handoff_dir: &Path,
        mut source: HandoffSource<'_>,
    ) -> Result<HandoffBundle, String> {
        let handoff_id = generate_handoff_id(session_id, &source_account.id, &target_account.id);
        let handoff_path = handoff_json_path(handoff_dir, &handoff_id);

        let mut watermark = None;
        let mut staged_transcript_path = None;
        let mut history = HandoffHistory::new(MAX_RECENT_TURNS);
        let mut background = None;

        if let Some(path) = source.path {
            let copy = path.file_name().map(|file_name| {
                handoff_dir
                    .join("staged-transcripts")
                    .join(&handoff_id)
                    .join(file_name)
            });
            let scan =
                |copy: Option<&Path>| scan_and_stage_transcript(path, copy, MAX_RECENT_TURNS).ok();
            let found = capture_watermark(path).ok().and_then(|mark| {
                let copied = copy
                    .as_deref()
                    .and_then(|copy| Some((scan(Some(copy))?, copy)));
                match copied {
                    Some((scanned, copy)) => Some((mark, scanned, Some(copy))),
                    // A disk without room for the copy can still hold the last turns.
                    None => Some((mark, scan(None)?, None)),
                }
            });
            if let Some((mark, scanned, copy)) = found {
                watermark = Some(mark);
                history = scanned.history;
                if scanned.pending_question {
                    source.action = HandoffAction::Recap;
                }
                staged_transcript_path = copy.map(|copy| copy.to_string_lossy().into_owned());
                background = match target_account.provider {
                    ProviderKind::Claude => scanned.background.note(),
                    ProviderKind::Codex | ProviderKind::Antigravity | ProviderKind::Grok => {
                        (scanned.background).note_elsewhere(staged_transcript_path.as_deref())
                    }
                };
            } else {
                background = Some(source.unread(&mut history));
            }
        }

        let mut active_prompt = history.last_request();
        let inherited = history.inherit(&mut source, &mut active_prompt, handoff_dir);
        // Prefer the current client's bounded job list when it has one.
        let background = background.or(inherited);
        let (recent_turns, last_final_answer_index) = history.finish();

        let staged_note = staged_transcript_path.as_ref().map(|staged| {
            format!(
                "Staged Claude transcript available at {}.",
                vapor_core::typed_input::quote_path(staged)
            )
        });
        let continuation_prompt = source.action.prompt(
            cwd,
            &handoff_path,
            &[staged_note.as_deref(), background.as_deref()],
        );

        let bundle = HandoffBundle {
            handoff_id,
            session_id: session_id.clone(),
            cwd: cwd.to_string(),
            source_provider: source_account.provider,
            source_account: source_account.id.clone(),
            target_provider: target_account.provider,
            target_account: target_account.id.clone(),
            active_prompt,
            recent_turns,
            last_final_answer_index,
            background_note: background,
            redacted_screen_tail: screen_tail.to_string(),
            staged_transcript_path,
            watermark,
            continuation_prompt,
        };

        source
            .action
            .save(handoff_dir, bundle)
            .map_err(|err| format!("failed to write Claude handoff JSON: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_usage::test_dir;
    use vapor_proto::{AccountId, AccountReadiness};

    fn claude_account(id: &str, config_dir: Option<&Path>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: config_dir.map(|p| p.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn recorded_cwd(path: &Path) -> std::io::Result<Option<String>> {
        cwd_from_transcript(&fs::File::open(path)?, "")
    }

    /// Seen in Claude Code 2.1.357, one kind after the other, each with the newest file.
    #[test]
    fn continue_names_the_conversation_that_claude_code_would_open() {
        let dir = tempfile::tempdir().unwrap();
        let logins = ["one", "two"].map(|name| dir.path().join(name));
        let row = |kind: &str, by: &str, side: bool| serde_json::json!({"type": kind, "entrypoint": by, "isSidechain": side});
        // From the oldest to the newest.
        let conversations = [
            (0, vec![row("user", "cli", false)]),
            // A person began it, and a program went on.
            (
                1,
                vec![row("user", "cli", false), row("user", "sdk-cli", false)],
            ),
            (
                0,
                vec![row("user", "sdk-cli", false), row("user", "cli", false)],
            ),
            (1, vec![row("user", "sdk-ts", false)]),
            (0, vec![row("user", "cli", true)]),
            (1, vec![row("system", "cli", false)]),
        ];
        let id = |at: usize| format!("0198f0aa-1111-7222-8333-44445555666{at}");
        for (at, (login, rows)) in conversations.iter().enumerate() {
            let path = conversation_path(&logins[*login], "/work/app", &id(at));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
            fs::write(&path, rows).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            let written = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at as u64);
            file.set_modified(written).unwrap();
        }
        let named = |line: &str, cwd: &str| {
            let mut args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            name_the_last(&mut args, &logins, cwd);
            args.join(" ")
        };
        let resumes = format!("--verbose --resume {} hello", id(1));
        for option in ["-c", "--continue"] {
            assert_eq!(
                named(&format!("--verbose {option} hello"), "/work/app"),
                resumes
            );
        }
        // Nothing is there to go on with, or a program can mean its own conversation.
        for (line, cwd) in [
            ("--continue", "/work/other"),
            ("-p --continue", "/work/app"),
            ("-- --continue", "/work/app"),
        ] {
            assert_eq!(named(line, cwd), line);
        }
    }

    #[test]
    fn transcript_discovery_refuses_a_project_link_and_a_replaced_transcript() {
        let root = test_dir();
        let profile = root.join("profile");
        let outside = root.join("outside");
        let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        let filename = format!("{id}.jsonl");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join(&filename), r#"{"cwd":"/outside"}"#).unwrap();
        let projects = profile.join("projects");
        fs::create_dir_all(&projects).unwrap();
        if vapor_os::update::symlink(&outside, &projects.join("-outside")).is_err() {
            return;
        }
        assert!(find_conversation_anywhere(std::slice::from_ref(&profile), id).is_none());
        let local = projects.join("-local");
        fs::create_dir(&local).unwrap();
        let path = local.join(&filename);
        fs::write(&path, r#"{"cwd":"/local"}"#).unwrap();
        let found = find_conversation_anywhere(&[profile], id).unwrap();
        assert_eq!(found.recorded_cwd().unwrap().as_deref(), Some("/local"));
        fs::remove_file(&path).unwrap();
        vapor_os::update::symlink(&outside.join(filename), &path).unwrap();
        assert!(found.recorded_cwd().is_err());
    }

    #[test]
    fn background_work_still_running_is_named_for_the_next_client() {
        // Regression: a switch stopped the client's background shells and agents, and the
        // next client was not told, so the work they did was silently dropped.
        let lines = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"description":"Review the parser","prompt":"x","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"launched"}]},"toolUseResult":{"status":"async_launched","agentId":"a1b2"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_b","name":"Agent","input":{"description":"Done already","prompt":"y"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b","content":"launched"}]},"toolUseResult":{"status":"async_launched","agentId":"c3d4"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_c","name":"Bash","input":{"command":"cargo test --workspace\n  --all","run_in_background":true}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_c","content":"running"}]},"toolUseResult":{"backgroundTaskId":"bash_9"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_d","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_d","content":"file"}]},"toolUseResult":{"stdout":"file"}}"#,
            r#"{"type":"user","message":{"content":"<task-notification>\n<task-id>c3d4</task-id>\n<status>completed</status>\n</task-notification>"}}"#,
            "not json",
        ]
        .join("\n");
        let work = interrupted_background(&lines);
        assert_eq!(
            work,
            [
                BackgroundWork {
                    kind: BackgroundWorkKind::Agent,
                    id: "a1b2".into(),
                    name: None,
                    run_id: None,
                },
                BackgroundWork {
                    kind: BackgroundWorkKind::Shell,
                    id: "bash_9".into(),
                    name: None,
                    run_id: None,
                },
            ]
        );
        let note = background_note(&work).unwrap();
        assert!(note.contains("`bash_9`"), "{note}");
        assert!(note.contains("`a1b2`"), "{note}");
        assert!(!note.contains("cargo test"), "{note}");
        assert!(!note.contains("Review the parser"), "{note}");
        assert!(note.contains("SendMessage"), "{note}");
        assert!(
            background_note(&[BackgroundWork {
                kind: BackgroundWorkKind::Shell,
                id: "bash_1\x1b[201~".into(),
                name: None,
                run_id: None,
            }])
            .is_none()
        );
        assert!(!note.contains("c3d4"), "{note}");
        assert_eq!(background_note(&[]), None);
        assert!(interrupted_background("").is_empty());
    }

    #[test]
    fn agents_that_the_login_refused_are_named_until_the_conversation_is_answered() {
        // Regression: an agent that met the limit counts as failed, so the next client heard
        // only Claude Code's own advice, to wait with it until the limit resets.
        let notice = |status: &str, summary: &str| {
            serde_json::json!({"type": "user", "message": {"role": "user", "content": format!(
                "<task-notification>\n<task-id>a1b2</task-id>\n<status>{status}</status>\n\
                 <summary>{summary}</summary>\n</task-notification>"
            )}})
        };
        let ended = "Agent \"Sort\" failed: Agent terminated early due to an API error: ";
        let at_limit = notice(
            "failed",
            &format!(
                "{ended}You've hit your weekly limit (error type rate_limit, HTTP 429, model sent to the API: m)"
            ),
        );
        let refusal = serde_json::json!({"type": "assistant", "isApiErrorMessage": true,
            "error": "rate_limit", "message": {"role": "assistant", "model": "<synthetic>",
            "content": [{"type": "text", "text": "You've hit your weekly limit"}]}});
        let answer = serde_json::json!({"type": "assistant", "message": {"role": "assistant",
            "model": "m", "content": [{"type": "text", "text": "I start it again later."}]}});
        let told = |rows: &[&Value]| {
            let mut work = BackgroundTracker::default();
            for row in rows {
                work.observe(row);
            }
            work.note()
        };

        // The client writes the notice twice, when it queues it and when it delivers it.
        let note = told(&[&at_limit, &at_limit, &refusal]).unwrap();
        assert_eq!(note.matches("`a1b2`").count(), 1, "{note}");
        assert!(note.contains("SendMessage"), "{note}");

        // The model that answered has decided about it. A later move doesn't start it again.
        assert_eq!(told(&[&at_limit, &answer, &refusal]), None);
        // It ended well in the end, or it failed for a reason that another login shares.
        let finished = notice("completed", "Agent \"Sort\" finished");
        assert_eq!(told(&[&at_limit, &finished, &refusal]), None);
        let too_long = format!("{ended}Prompt is too long (error type invalid_request, HTTP 400)");
        assert_eq!(told(&[&notice("failed", &too_long), &refusal]), None);
        // Someone woke it up, so it is work that was running.
        let resumed =
            serde_json::json!({"type": "user", "toolUseResult": {"resumedAgentId": "a1b2"}});
        let note = told(&[&at_limit, &resumed, &refusal]).unwrap();
        assert!(note.contains("Background agents: `a1b2`."), "{note}");
        assert!(!note.contains("refused"), "{note}");
    }

    #[test]
    fn another_client_reads_where_the_unfinished_background_work_is_described() {
        // Regression: Codex and Antigravity were told to resume Claude Code's agents with
        // SendMessage. They have neither those agents nor that tool.
        let dir = test_dir();
        let (profile, handoffs) = (dir.join("src-claude"), dir.join("handoffs"));
        let cwd = "/Users/dev/src/vapor";
        let project = profile.join("projects").join(slug_for_cwd(cwd));
        fs::create_dir_all(&project).unwrap();
        let rows = [
            serde_json::json!({"type": "user", "message": {"role": "user", "content": "Plan the week"}}),
            serde_json::json!({"type": "assistant", "message": {"role": "assistant", "model": "m", "content": [
                {"type": "tool_use", "id": "t1", "name": "Agent", "input": {"description": "Sort the menu", "prompt": "Sort it by day"}},
                {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "sleep 60", "run_in_background": true}}]}}),
            serde_json::json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "launched"}]},
                "toolUseResult": {"status": "async_launched", "agentId": "a1b2", "description": "Sort the menu", "prompt": "Sort it by day"}}),
            serde_json::json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t2", "content": "running"}]},
                "toolUseResult": {"backgroundTaskId": "bash_9"}}),
            serde_json::json!({"type": "user", "message": {"role": "user", "content":
                "<task-notification>\n<task-id>a1b2</task-id>\n<status>failed</status>\n<summary>Agent \"Sort the menu\" failed: You've hit your weekly limit (error type rate_limit, HTTP 429)</summary>\n</task-notification>"}}),
        ]
        .map(|row| row.to_string() + "\n")
        .concat();
        fs::write(
            project.join("550e8400-e29b-41d4-a716-446655440099.jsonl"),
            rows,
        )
        .unwrap();
        let source = claude_account("claude:src", Some(&profile));
        let handoff = |provider, id: &str| {
            let target = AccountRecord {
                provider,
                ..claude_account(id, None)
            };
            let session = SessionId("sess-away".to_string());
            ClaudeAdapter::new()
                .build_handoff(&session, cwd, &source, &target, "limit", &handoffs)
                .unwrap()
        };

        for (provider, id) in [
            (ProviderKind::Codex, "codex:b"),
            (ProviderKind::Antigravity, "antigravity:b"),
        ] {
            let bundle = handoff(provider, id);
            let note = bundle.background_note.unwrap();
            assert!(!note.contains("SendMessage"), "{note}");
            assert!(
                note.contains("`a1b2`") && note.contains("`bash_9`"),
                "{note}"
            );
            // The file that the note names has the whole task. The typed line has none of it.
            let staged = bundle.staged_transcript_path.unwrap();
            assert!(note.contains(&staged), "{note}");
            let task = fs::read_to_string(&staged).unwrap();
            assert!(
                (task.lines()).any(|row| row.contains("a1b2") && row.contains("Sort it by day"))
            );
            let typed = bundle.continuation_prompt;
            assert!(!typed.contains("menu") && !note.contains("menu"), "{typed}");
        }
        let note = handoff(ProviderKind::Claude, "claude:b").background_note;
        assert!(note.is_some_and(|note| note.contains("continue each with SendMessage")));
    }

    #[test]
    fn workflows_and_monitors_are_tracked_and_completions_settled() {
        // Regression: Claude Code 2.1.355 runs background Workflows and Monitors whose
        // launches were invisible to interrupted_background, and completed tasks can sit
        // in queue-operation rows or expire with `[Monitor expired ...]`.
        let lines = [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_wf1","name":"Workflow","input":{"script":"..."}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_wf1","content":"started"}]},"toolUseResult":{"status":"async_launched","taskId":"wf_task_1","workflowName":"review-pass","runId":"wf_run_001"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_wf2","name":"Workflow","input":{"script":"..."}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_wf2","content":"started"}]},"toolUseResult":{"status":"async_launched","taskId":"wf_task_2","workflowName":"build-check","runId":"wf_run_002"}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"<task-notification>\n<task-id>wf_task_2</task-id>\n<status>completed</status>\n</task-notification>"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_m1","name":"Monitor","input":{"command":"check.py","description":"watch","timeout_ms":1800000}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_m1","content":"started"}]},"toolUseResult":{"taskId":"mon_1","timeoutMs":1800000,"persistent":false}}"#,
            r#"{"type":"user","message":{"content":"<task-notification>\n<task-id>mon_1</task-id>\n<event>[Monitor expired after 30m with 3 events delivered. Re-arm it if you still need the watch.]</event>\n</task-notification>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_m2","name":"Monitor","input":{"command":"check.py","description":"watch","timeout_ms":1800000}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_m2","content":"started"}]},"toolUseResult":{"taskId":"mon_2","timeoutMs":1800000,"persistent":false}}"#,
        ]
        .join("\n");
        let work = interrupted_background(&lines);
        assert_eq!(
            work,
            [
                BackgroundWork {
                    kind: BackgroundWorkKind::Workflow,
                    id: "wf_task_1".into(),
                    name: Some("review-pass".into()),
                    run_id: Some("wf_run_001".into()),
                },
                BackgroundWork {
                    kind: BackgroundWorkKind::Monitor,
                    id: "mon_2".into(),
                    name: None,
                    run_id: None,
                },
            ]
        );
        let note = background_note(&work).unwrap();
        let relaunch =
            "`review-pass` (`wf_run_001`). Relaunch each with its script and `resumeFromRunId`.";
        assert!(note.contains(relaunch), "{note}");
        assert!(note.contains("`mon_2`"), "{note}");
        assert!(!note.contains("wf_task_2"), "{note}");
        assert!(!note.contains("mon_1"), "{note}");
    }

    #[test]
    fn build_handoff_strips_base64_media_and_telemetry_from_staged_transcript() {
        let dir = test_dir();
        let src_cfg = dir.join("src-claude");
        let handoff_dir = dir.join("handoffs");
        let cwd = "/Users/dev/src/vapor";
        let project_dir = src_cfg.join("projects").join(slug_for_cwd(cwd));
        fs::create_dir_all(&project_dir).unwrap();

        let big_b64 = "iVBORw0KGgoAAAANSUhEUg".repeat(40);
        let transcript_path = project_dir.join("550e8400-e29b-41d4-a716-446655440099.jsonl");
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"Check the screenshot"}}"#.to_string(),
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_img","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{big_b64}"}}}}]}}]}},"toolUseResult":{{"type":"image","file":{{"filePath":"/tmp/shot.png","base64":"{big_b64}"}}}}}}"#
            ),
            r#"{"type":"api-request-blob","sessionId":"s1","payload":"huge-telemetry"}"#.to_string(),
            r#"{"type":"data-flow-records","records":[]}"#.to_string(),
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reviewed shot.png."}]}}"#.to_string(),
        ]
        .join("\n")
            + "\n";
        fs::write(&transcript_path, &lines).unwrap();

        let src_account = claude_account("claude:src", Some(&src_cfg));
        let dst_account = claude_account("claude:dst", None);
        let bundle = ClaudeAdapter::new()
            .build_handoff(
                &SessionId("sess-media".to_string()),
                cwd,
                &src_account,
                &dst_account,
                "limit",
                &handoff_dir,
            )
            .unwrap();

        // Original file is untouched and watermark matches its exact original size.
        assert_eq!(
            bundle.watermark.as_ref().unwrap().byte_len,
            lines.len() as u64
        );
        assert_eq!(
            bundle.active_prompt.as_deref(),
            Some("Check the screenshot")
        );
        assert_eq!(bundle.recent_turns.len(), 2);

        let staged = fs::read_to_string(bundle.staged_transcript_path.as_deref().unwrap()).unwrap();
        assert!(!staged.contains(&big_b64), "raw base64 should be stripped");
        assert!(staged.contains("[omitted media:"), "{staged}");
        assert!(
            staged.contains("/tmp/shot.png"),
            "filePath metadata should remain"
        );
        assert!(
            staged.contains("image/png"),
            "media_type metadata should remain"
        );
        assert!(
            !staged.contains("api-request-blob"),
            "telemetry should be skipped"
        );
        assert!(
            !staged.contains("data-flow-records"),
            "telemetry should be skipped"
        );
        for row in staged.lines() {
            serde_json::from_str::<Value>(row).expect("every staged line must remain valid JSON");
        }
    }

    #[test]
    fn strip_media_preserves_short_data_and_non_media_fields() {
        let short = r#"{"type":"user","data":"abc123","base64":"short"}"#;
        assert!(matches!(
            strip_media_from_jsonl_line(short),
            Cow::Borrowed(_)
        ));
        let non_b64 = format!(
            r#"{{"type":"base64","data":"{}"}}"#,
            "hello world with spaces! ".repeat(20)
        );
        assert!(matches!(
            strip_media_from_jsonl_line(&non_b64),
            Cow::Borrowed(_)
        ));
        let data_url = format!(
            r#"{{"data":"data:image/png;base64,{}","keep":"ok"}}"#,
            "ABCD1234".repeat(50)
        );
        let stripped = strip_media_from_jsonl_line(&data_url);
        let parsed: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["keep"], "ok");
        assert!(
            parsed["data"]
                .as_str()
                .unwrap()
                .starts_with("[omitted media:")
        );
    }

    #[test]
    fn carry_conversation_files_includes_workflows_folder() {
        let dir = test_dir();
        let src = dir.join("src");
        let dst = dir.join("dst");
        let cwd = "/Users/dev/src/vapor";
        let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        let wf_dir = src
            .join("projects")
            .join(slug_for_cwd(cwd))
            .join(id)
            .join("workflows")
            .join("scripts");
        fs::create_dir_all(&wf_dir).unwrap();
        fs::write(wf_dir.join("check.js"), "export const meta = {};").unwrap();

        let carried = carry_conversation_files(&src, &dst, cwd, id, id).unwrap();
        assert_eq!(carried.copied, 1);
        let copied = dst
            .join("projects")
            .join(slug_for_cwd(cwd))
            .join(id)
            .join("workflows")
            .join("scripts")
            .join("check.js");
        assert_eq!(
            fs::read_to_string(copied).unwrap(),
            "export const meta = {};"
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]

        #[test]
        fn strip_media_keeps_valid_json_and_strips_large_base64(
            note in "[^\x00-\x1f\"\\\\]{0,40}",
            path in "/[a-z0-9/_-]{1,30}\\.png",
            b64_chunk in "[A-Za-z0-9+/]{32,64}",
            repeats in 9usize..16,
        ) {
            let payload = b64_chunk.repeat(repeats);
            let record = serde_json::json!({
                "type": "user",
                "note": note,
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": payload,
                        }
                    }]
                },
                "toolUseResult": {
                    "file": {
                        "filePath": path,
                        "base64": payload,
                    }
                }
            });
            let line = serde_json::to_string(&record).unwrap();
            let stripped = strip_media_from_jsonl_line(&line);
            let parsed: Value = serde_json::from_str(&stripped).unwrap();
            proptest::prop_assert_eq!(parsed["note"].as_str(), Some(note.as_str()));
            proptest::prop_assert_eq!(
                parsed["toolUseResult"]["file"]["filePath"].as_str(),
                Some(path.as_str())
            );
            proptest::prop_assert!(
                parsed["message"]["content"][0]["source"]["data"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("[omitted media:"))
            );
            proptest::prop_assert!(
                parsed["toolUseResult"]["file"]["base64"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("[omitted media:"))
            );
            proptest::prop_assert!(!stripped.contains(&payload));
        }

        #[test]
        fn strip_media_never_panics_on_arbitrary_input(raw in ".*") {
            let _ = strip_media_from_jsonl_line(&raw);
        }
    }

    #[test]
    fn a_command_line_picks_the_model_only_with_its_model_option() {
        // Regression: a session resumed by id was routed as if it chose its model, so a
        // login whose default model was at its limit was picked first.
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        assert!(!picks_model(&args(&["--resume", id])));
        assert!(!picks_model(&args(&[])));
        assert!(!picks_model(&args(&["--", "--model", "opus"])));
        assert!(picks_model(&args(&["--resume", id, "--model", "opus"])));
        assert!(picks_model(&args(&["--model=opus"])));
    }

    #[test]
    fn a_command_line_names_the_conversation_it_resumes_or_pins() {
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        for line in [
            &["--resume", id][..],
            &["-r", id],
            &[&format!("--resume={id}")],
            &["--model", "opus", "--session-id", id],
            &[&format!("--session-id={id}"), "--", "hello"],
        ] {
            assert_eq!(named_conversation(&args(line)), Some(id.into()), "{line:?}");
        }
        // A fork is named by the id it is given, never by the conversation it forks.
        let fork = "0f8e6c1a-9999-4222-8333-444455556666";
        assert_eq!(
            named_conversation(&args(&[
                "--resume",
                id,
                "--fork-session",
                "--session-id",
                fork
            ])),
            Some(fork.into())
        );
        for line in [
            &[][..],
            &["--resume"],
            &["--resume", id, "--fork-session"],
            &["--", "--resume", id],
            &["--resume", "../../etc/passwd"],
            &["--resume", "fix-it"],
            &["-r", "--model", "opus"],
            &["--continue"],
        ] {
            assert_eq!(named_conversation(&args(line)), None, "{line:?}");
        }
    }

    #[test]
    fn a_fork_is_named_once_and_then_resumed_by_that_name() {
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let fork = "0f8e6c1a-9999-4222-8333-444455556666";
        let mut line = args(&[
            "--model",
            "opus",
            "--resume",
            id,
            "--fork-session",
            "--",
            "hi",
        ]);
        assert_eq!(forked_conversation(&line), Some((3, id.into())));
        assert_eq!(resumed_conversation(&line), None);
        assert_eq!(pin_fork(&mut line, fork), Some(fork.into()));
        assert_eq!(
            line,
            args(&[
                "--model",
                "opus",
                "--resume",
                id,
                "--fork-session",
                "--session-id",
                fork,
                "--",
                "hi"
            ])
        );
        assert_eq!(named_conversation(&line), Some(fork.into()));
        // A second pin keeps the first name.
        assert_eq!(
            pin_fork(&mut line, "0f8e6c1a-7777-4222-8333-444455556666"),
            Some(fork.into())
        );
        assert!(continue_fork(&mut line, fork));
        assert_eq!(
            line,
            args(&["--model", "opus", "--resume", fork, "--", "hi"])
        );
        assert_eq!(resumed_conversation(&line), Some((3, fork.into())));
        assert!(!continue_fork(&mut line, fork), "no longer a fork");

        let mut spelled = args(&[
            &format!("--resume={id}"),
            "--fork-session",
            &format!("--session-id={fork}"),
        ]);
        assert!(continue_fork(&mut spelled, fork));
        assert_eq!(spelled, args(&[&format!("--resume={fork}")]));
        // Nothing to name or continue without a fork.
        let mut plain = args(&["--resume", id]);
        assert_eq!(pin_fork(&mut plain, fork), None);
        assert!(!continue_fork(&mut plain, fork));
        assert_eq!(plain, args(&["--resume", id]));
    }

    #[test]
    fn a_command_line_loses_the_conversation_it_names_and_nothing_else() {
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let fork = "0f8e6c1a-9999-4222-8333-444455556666";
        let one_word = [format!("--resume={id}"), format!("--session-id={id}")];
        for named in [
            &["--resume", id][..],
            &["-r", id],
            &["--session-id", id],
            &["--resume", id, "--fork-session", "--session-id", fork],
            &["--fork-session", "-r", id],
            &[&one_word[0], "--fork-session"],
            &[&one_word[1]],
            &["--worktree", "--resume", id],
            &["-w", "export", "--tmux", "--resume", id],
            &["--resume", id, "--worktree=export", "--tmux=classic"],
        ] {
            let rest = ["--model", "opus", "--", "--resume", id];
            let mut line = args(&[&rest[..2], named, &rest[2..]].concat());
            without_conversation(&mut line);
            assert_eq!(line, args(&rest), "{named:?}");
        }
    }

    /// Claude Code 2.1.357 opens a conversation only in the folder to which `/cd` or a worktree
    /// moved it. From the first folder it finds none.
    #[test]
    fn a_conversation_opens_in_the_folder_to_which_it_moved() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("login");
        let [first, moved, gone] = ["first", "moved", "gone"].map(|name| {
            let folder = root.path().join(name);
            folder.to_str().unwrap().to_owned()
        });
        fs::create_dir_all(Path::new(&first)).unwrap();
        fs::create_dir_all(Path::new(&moved).join("src")).unwrap();
        let below = format!("{moved}/src");
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let row = |cwd: &str| serde_json::json!({"type": "user", "cwd": cwd}).to_string() + "\n";
        for (filed, rows, at, opens) in [
            (&first, row(&first), &first, Some(&first)),
            (&moved, row(&first) + &row(&moved), &first, Some(&moved)),
            (&moved, row(&first) + &row(&below), &below, Some(&moved)),
            // Nothing was said there yet, but the client works there.
            (&moved, row(&first), &moved, Some(&moved)),
            (&gone, row(&gone), &gone, None),
        ] {
            let path = conversation_path(&profile, filed, id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, rows).unwrap();
            let case = format!("{filed}, last in {at}");
            assert_eq!(folder_of(&profile, id, at).as_ref(), opens, "{case}");
            assert_eq!(project_of(&profile, id, at), slug_for_cwd(filed), "{case}");
            fs::remove_file(path).unwrap();
        }
        // The login had the conversation before it moved.
        for (cwd, hour) in [(&first, 1), (&moved, 2)] {
            let path = conversation_path(&profile, cwd, id);
            fs::write(&path, row(cwd)).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            let written = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(hour * 3_600);
            file.set_modified(written).unwrap();
        }
        assert_eq!(folder_of(&profile, id, &first).as_ref(), Some(&moved));
        assert_eq!(project_of(&profile, id, &first), slug_for_cwd(&moved));
        for cwd in [&first, &moved] {
            fs::remove_file(conversation_path(&profile, cwd, id)).unwrap();
        }
        assert_eq!(folder_of(&profile, id, &first), None);
        assert_eq!(project_of(&profile, id, &first), slug_for_cwd(&first));
    }

    #[test]
    fn a_client_opens_a_conversation_only_when_it_is_told_to() {
        for line in [
            &["--continue"][..],
            &["-c"],
            &["--model", "opus", "--resume"],
            &["-r", "the export"],
            &["--resume=0f8e6c1a-1111-4222-8333-444455556666"],
            &["--from-pr", "7"],
        ] {
            assert!(opens_conversation(&args(line)), "{line:?}");
        }
        for line in [&["--session-id", "x"][..], &["--", "--resume"], &["fix it"]] {
            assert!(!opens_conversation(&args(line)), "{line:?}");
        }
    }

    #[test]
    fn a_resume_without_an_id_opens_the_clients_own_list() {
        let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        let named = format!("--resume={id}");
        for (line, list) in [
            (&["--resume"][..], true),
            (&["--model", "opus", "-r"], true),
            (&["-r", "export"], true),
            (&["--resume=export"], true),
            (&["--resume", id], false),
            (&[named.as_str()], false),
            (&["--resume", "--fork-session"], false),
            (&["--continue"], false),
            (&["--", "--resume"], false),
        ] {
            let args: Vec<String> = line.iter().map(|&arg| arg.to_owned()).collect();
            assert_eq!(opens_its_list(&args), list, "{line:?}");
        }
    }

    #[test]
    fn a_resumed_conversation_is_found_and_replaced_in_its_own_spelling() {
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        let branch = "0f8e6c1a-9999-4222-8333-444455556666";
        for (line, at) in [
            (&["--resume", id][..], 1),
            (&["--model", "opus", "-r", id], 3),
            (&[&format!("--resume={id}"), "--", "hi"], 0),
        ] {
            let mut line = args(line);
            assert_eq!(resumed_conversation(&line), Some((at, id.into())));
            assert!(resume_instead(&mut line, branch));
            assert_eq!(resumed_conversation(&line), Some((at, branch.into())));
        }
        for line in [
            &["--session-id", id][..],
            &["--resume", id, "--fork-session"],
            &["--", "--resume", id],
            &["--resume"],
            &["--resume", "../x"],
        ] {
            let mut line = args(line);
            assert_eq!(resumed_conversation(&line), None, "{line:?}");
            let before = line.clone();
            assert!(!resume_instead(&mut line, branch));
            assert_eq!(line, before);
        }
    }

    #[test]
    fn the_signed_in_email_is_the_profiles_own() {
        let root = test_dir();
        let (profile, home) = (root.join("profile"), root.join("home"));
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&home).unwrap();
        assert_eq!(signed_in_email(Some(&profile), Some(&home)), None);
        fs::write(
            profile.join(".claude.json"),
            r#"{"projects":{},"oauthAccount":{"emailAddress":" user@example.com ","accountUuid":"x"}}"#,
        )
        .unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"home@example.com"}}"#,
        )
        .unwrap();
        assert_eq!(
            signed_in_email(Some(&profile), Some(&home)).as_deref(),
            Some("user@example.com")
        );
        // The default profile keeps its file in the home folder.
        assert_eq!(
            signed_in_email(None, Some(&home)).as_deref(),
            Some("home@example.com")
        );
        assert_eq!(signed_in_email(None, None), None);
        for body in [
            r#"{"oauthAccount":{}}"#,
            r#"{"oauthAccount":{"emailAddress":"not an address"}}"#,
            r#"{"email":"user@example.com"}"#,
            "not json",
        ] {
            fs::write(profile.join(".claude.json"), body).unwrap();
            assert_eq!(signed_in_email(Some(&profile), Some(&home)), None, "{body}");
        }
    }

    #[test]
    fn the_copied_conversation_is_the_one_new_transcript_owned_by_login() {
        let root = test_dir();
        let (cwd, original) = ("/w/p", "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab");
        let branch = "0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab";
        let since = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5_000);
        let owner = |id: &str, via: &str| {
            format!(
                r#"{{"type":"session-owner","accountUuid":"u","organizationUuid":"o"{via},"sessionId":"{id}"}}"#
            ) + "\n{\"type\":\"user\"}\n"
        };
        let mut known = std::collections::BTreeSet::new();
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since),
            None
        );
        // The original, owned by the account that started it, and older transcripts.
        write_at(
            &conversation_path(&root, cwd, original),
            &owner(original, ""),
            6_000,
        );
        let old = "0f8e6c1a-cccc-4bbb-8ccc-0123456789ab";
        write_at(
            &conversation_path(&root, cwd, old),
            &owner(old, r#","via":"login""#),
            4_000,
        );
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since),
            None
        );
        // The copy.
        write_at(
            &conversation_path(&root, cwd, branch),
            &owner(branch, r#","via":"login""#),
            6_000,
        );
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since).as_deref(),
            Some(branch)
        );
        // A record for another id, or a first record of another kind, is not a copy.
        let other = "0f8e6c1a-dddd-4bbb-8ccc-0123456789ab";
        write_at(
            &conversation_path(&root, cwd, other),
            &owner(branch, r#","via":"login""#),
            6_000,
        );
        write_at(
            &conversation_path(&root, cwd, "0f8e6c1a-eeee-4bbb-8ccc-0123456789ab"),
            "{\"type\":\"user\",\"via\":\"login\"}\n",
            6_000,
        );
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since).as_deref(),
            Some(branch)
        );
        // Two copies at once cannot be told apart.
        write_at(
            &conversation_path(&root, cwd, other),
            &owner(other, r#","via":"login""#),
            6_000,
        );
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since),
            None
        );
        // A copy that was there before the question, written to since, is not this one.
        known.insert(other.to_string());
        assert_eq!(
            find_copied_conversation(&root, cwd, original, &known, since).as_deref(),
            Some(branch)
        );
        assert_eq!(conversation_ids(&root, cwd).len(), 5);
    }

    fn write_at(path: &Path, body: &str, secs: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn the_newest_copy_of_a_conversation_is_found_in_any_profile() {
        let root = test_dir();
        let (a, b, c) = (root.join("a"), root.join("b"), root.join("missing"));
        let id = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        let older = conversation_path(&a, "/w/one", id);
        let newer = conversation_path(&b, "/w/two", id);
        write_at(&older, "{}\n", 100);
        write_at(&newer, "{}\n", 200);
        // Another conversation, and a folder named like this one, are not this one.
        write_at(
            &conversation_path(&a, "/w/one", "0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab"),
            "{}\n",
            300,
        );
        fs::create_dir_all(conversation_path(&a, "/w/three", id)).unwrap();
        let profiles = [c.clone(), a.clone(), b.clone()];
        let found = find_conversation_anywhere(&profiles, id).unwrap();
        assert_eq!(found.profile, b);
        assert_eq!(found.path, newer);
        // Written at the same moment, the profile listed first wins.
        write_at(&older, "{}\n", 200);
        assert_eq!(
            find_conversation_anywhere(&profiles, id).unwrap().profile,
            a
        );
        assert_eq!(
            find_conversation_anywhere(&[c], id),
            None,
            "a profile that does not exist holds nothing"
        );
        assert_eq!(
            find_conversation_anywhere(&profiles, "0f8e6c1a-cccc-4bbb-8ccc-0123456789ab"),
            None
        );
        assert_eq!(find_conversation_anywhere(&profiles, "../a"), None);
    }

    #[test]
    fn a_transcript_names_the_folder_of_its_last_record() {
        let root = test_dir();
        let path = root.join("t.jsonl");
        write_at(
            &path,
            concat!(
                r#"{"type":"user","cwd":"/w/first","sessionId":"x"}"#,
                "\n",
                r#"{"type":"user","cwd":"/w/last","sessionId":"x"}"#,
                "\n",
                r#"{"type":"summary","summary":"no folder"}"#,
                "\n",
                r#"{"type":"user","cwd":"relative/folder"}"#,
                "\n",
                "not json\n",
            ),
            100,
        );
        assert_eq!(recorded_cwd(&path).unwrap().as_deref(), Some("/w/last"));

        // Only the end is read: a long transcript names the folder near its end.
        let filler = format!(
            "{{\"type\":\"assistant\",\"text\":\"{}\"}}\n",
            "x".repeat(1024)
        );
        let mut long = String::from("{\"cwd\":\"/w/start\"}\n");
        for _ in 0..600 {
            long.push_str(&filler);
        }
        long.push_str("{\"cwd\":\"/w/end\"}\n");
        long.push_str(&filler);
        write_at(&path, &long, 100);
        assert_eq!(recorded_cwd(&path).unwrap().as_deref(), Some("/w/end"));

        // A record longer than the first read is found by the longer one.
        let huge = format!(
            "{{\"cwd\":\"/w/huge\",\"text\":\"{}\"}}\n",
            "y".repeat(300 * 1024)
        );
        write_at(&path, &format!("{filler}{huge}"), 100);
        assert_eq!(recorded_cwd(&path).unwrap().as_deref(), Some("/w/huge"));

        write_at(&path, "{\"type\":\"summary\"}\n", 100);
        assert_eq!(recorded_cwd(&path).unwrap(), None);
        // With none in the first read, the longer one reaches further back.
        write_at(&path, &long[..long.find("{\"cwd\":\"/w/end").unwrap()], 100);
        assert_eq!(recorded_cwd(&path).unwrap().as_deref(), Some("/w/start"));
        assert!(recorded_cwd(&root.join("absent.jsonl")).is_err());
    }

    #[test]
    fn placing_a_conversation_copies_it_to_the_leased_account() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        write_at(&conversation_path(&src, cwd, id), "a\n", 2_000);
        let placed = place_conversation(&src, &dst, cwd, id, 9).unwrap();
        assert_eq!(placed.path, conversation_path(&dst, cwd, id));
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "a\n");
        assert!(placed.wrote.is_some());
        assert_eq!(placed.moved_aside, None);
        // The same account needs no copy.
        let same = place_conversation(&src, &src, cwd, id, 9).unwrap();
        assert_eq!(same.path, conversation_path(&src, cwd, id));
        assert_eq!(same.wrote, None);
        assert_eq!(undo_placement(&same), Undone::Nothing);
        // Taken back unused, the placed copy goes; the source stays.
        assert_eq!(undo_placement(&placed), Undone::Removed);
        assert!(!placed.path.exists());
        assert!(conversation_path(&src, cwd, id).is_file());
    }

    #[test]
    fn a_placement_is_taken_back_only_while_nobody_changed_it() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        write_at(&conversation_path(&src, cwd, id), "newest\n", 3_000);
        write_at(&conversation_path(&dst, cwd, id), "older\n", 1_000);
        // The older copy is moved aside, and put back when the placement is taken back.
        let placed = place_conversation(&src, &dst, cwd, id, 77).unwrap();
        let aside = placed.moved_aside.clone().unwrap();
        assert_eq!(undo_placement(&placed), Undone::Removed);
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "older\n");
        assert!(!aside.exists());

        // The client wrote to the placed copy: it stays, and so does the older one.
        let placed = place_conversation(&src, &dst, cwd, id, 78).unwrap();
        fs::write(&placed.path, "newest\nmore\n").unwrap();
        assert!(matches!(undo_placement(&placed), Undone::Kept(_)));
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "newest\nmore\n");
        assert!(placed.moved_aside.as_ref().unwrap().is_file());

        // Same length, other bytes, same time: still a change.
        let root = test_dir();
        let (src, dst) = (root.join("a"), root.join("b"));
        write_at(&conversation_path(&src, cwd, id), "aaaa\n", 3_000);
        let placed = place_conversation(&src, &dst, cwd, id, 1).unwrap();
        let modified = fs::metadata(&placed.path).unwrap().modified().unwrap();
        fs::write(&placed.path, "bbbb\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&placed.path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(matches!(undo_placement(&placed), Undone::Kept(_)));
        assert!(placed.path.is_file());

        // Something appeared where the older copy goes back: it stays, and so does the
        // older copy.
        let root = test_dir();
        let (src, dst) = (root.join("a"), root.join("b"));
        write_at(&conversation_path(&src, cwd, id), "new\n", 3_000);
        write_at(&conversation_path(&dst, cwd, id), "old\n", 1_000);
        let placed = place_conversation(&src, &dst, cwd, id, 5).unwrap();
        let aside = placed.moved_aside.clone().unwrap();
        assert!(remove_if_unchanged(&placed.path, placed.wrote.as_ref().unwrap()).is_ok());
        fs::write(&placed.path, "theirs\n").unwrap();
        assert!(put_back(&aside, &placed.path).is_err());
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "theirs\n");
        assert_eq!(fs::read_to_string(&aside).unwrap(), "old\n");

        // The source is gone: the placed copy is the last one, and stays.
        let root = test_dir();
        let (src, dst) = (root.join("a"), root.join("b"));
        write_at(&conversation_path(&src, cwd, id), "only\n", 3_000);
        let placed = place_conversation(&src, &dst, cwd, id, 5).unwrap();
        fs::remove_file(conversation_path(&src, cwd, id)).unwrap();
        assert!(matches!(undo_placement(&placed), Undone::Kept(_)));
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "only\n");

        // The moved-aside copy went missing: nothing is removed.
        let root = test_dir();
        let (src, dst) = (root.join("a"), root.join("b"));
        write_at(&conversation_path(&src, cwd, id), "new\n", 3_000);
        write_at(&conversation_path(&dst, cwd, id), "old\n", 1_000);
        let placed = place_conversation(&src, &dst, cwd, id, 5).unwrap();
        fs::remove_file(placed.moved_aside.as_ref().unwrap()).unwrap();
        assert!(matches!(undo_placement(&placed), Undone::Kept(_)));
        assert_eq!(fs::read_to_string(&placed.path).unwrap(), "new\n");
    }

    #[test]
    fn only_an_unused_copy_of_the_original_is_removed() {
        let root = test_dir();
        let (cwd, original, copy) = (
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
            "0f8e6c1a-bbbb-4bbb-8ccc-0123456789ab",
        );
        let owner =
            format!("{{\"type\":\"session-owner\",\"via\":\"login\",\"sessionId\":\"{copy}\"}}\n");
        // As Claude Code writes them: records with ids, and others without, last of all.
        let body: String = (1..=20)
            .map(|n| format!("{{\"type\":\"user\",\"uuid\":\"m-{n}\"}}\n"))
            .chain(["{\"type\":\"cost-state\"}\n".to_owned()])
            .collect();
        let body = body.as_str();
        write_at(&conversation_path(&root, cwd, original), body, 1_000);
        let at = |secs| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let copy_path = conversation_path(&root, cwd, copy);

        // Written after its client stopped: kept.
        write_at(&copy_path, &format!("{owner}{body}"), 3_000);
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
        // Not the original's: kept.
        write_at(
            &copy_path,
            &format!("{owner}{{\"uuid\":\"other\"}}\n"),
            2_000,
        );
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
        assert!(copy_path.is_file());
        // The owner line alone does not make it the original's.
        write_at(&copy_path, &owner.replace(copy, "m-2"), 2_000);
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
        // Too few of the original's records: kept.
        let some: String = body.lines().take(17).map(|l| format!("{l}\n")).collect();
        write_at(&copy_path, &format!("{owner}{some}"), 2_000);
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
        // A turn taken on the copy: kept.
        write_at(
            &copy_path,
            &format!("{owner}{body}{{\"type\":\"user\",\"uuid\":\"new-1\"}}\n"),
            2_000,
        );
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
        assert!(copy_path.is_file());
        // A few left out, and records without an id added, as Claude Code copies: the
        // original's, and nothing more.
        let most: String = body
            .lines()
            .enumerate()
            .filter(|(n, _)| *n != 7 && *n != 8)
            .map(|(_, l)| format!("{l}\n"))
            .collect();
        write_at(
            &copy_path,
            &format!("{owner}{{\"type\":\"mode\"}}\n{most}"),
            2_000,
        );
        assert_eq!(
            remove_unused_copy(&root, cwd, original, copy, at(2_000)),
            Ok(())
        );
        // The original's, and untouched since its client stopped: removed.
        write_at(&copy_path, &format!("{owner}{body}"), 2_000);
        assert_eq!(
            remove_unused_copy(&root, cwd, original, copy, at(2_000)),
            Ok(())
        );
        assert!(!copy_path.exists());
        assert!(conversation_path(&root, cwd, original).is_file());
        // Gone already: nothing to do, and it says so.
        assert!(remove_unused_copy(&root, cwd, original, copy, at(2_000)).is_err());
    }

    #[test]
    fn placing_a_conversation_never_loses_a_copy_the_target_already_has() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        // A newer copy on the target stays as it is.
        write_at(&conversation_path(&src, cwd, id), "old\n", 1_000);
        write_at(&conversation_path(&dst, cwd, id), "newer\n", 2_000);
        let placed = place_conversation(&src, &dst, cwd, id, 9).unwrap().path;
        assert_eq!(fs::read_to_string(&placed).unwrap(), "newer\n");
        // An older copy is kept beside the newer one that replaces it.
        write_at(&conversation_path(&src, cwd, id), "newest\n", 3_000);
        let placed = place_conversation(&src, &dst, cwd, id, 77).unwrap().path;
        assert_eq!(fs::read_to_string(&placed).unwrap(), "newest\n");
        let kept = placed.with_file_name(format!("{id}.jsonl.before-resume-77"));
        assert_eq!(fs::read_to_string(kept).unwrap(), "newer\n");
        // A client that opened the copy wrote to it, and then a message came to the original.
        let said =
            |at: &str| format!("{{\"type\":\"user\",\"uuid\":\"{at}\",\"timestamp\":\"{at}\"}}\n");
        let (first, last) = (
            said("2026-12-23T08:00:00.000Z"),
            said("2026-12-23T09:00:00.000Z"),
        );
        let all = format!("{first}{last}");
        write_at(&conversation_path(&src, cwd, id), &all, 4_000);
        let refusal = said("2026-12-23T10:00:00.000Z").replace("user", "assistant");
        let refusal = refusal.replace('}', r#","isApiErrorMessage":true}"#);
        for (now, own) in [(78, "{\"type\":\"mode\"}\n"), (79, &refusal)] {
            write_at(&placed, &format!("{first}{own}"), 5_000);
            place_conversation(&src, &dst, cwd, id, now).unwrap();
            assert_eq!(fs::read_to_string(&placed).unwrap(), all, "{own}");
        }
    }

    /// Some people let several logins share their conversations: `projects` is a link there.
    #[test]
    fn a_shared_folder_of_conversations_needs_no_copy() {
        let root = test_dir();
        let (one, two, older) = (root.join("a"), root.join("b"), root.join("c"));
        let (cwd, id) = ("/w/p", "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab");
        let said = concat!(
            r#"{"type":"user","uuid":"1","timestamp":"2026-12-23T08:00:00.000Z"}"#,
            "\n"
        );
        write_at(&conversation_path(&one, cwd, id), said, 1_000);
        write_at(&conversation_path(&older, cwd, id), said, 500);
        fs::create_dir_all(&two).unwrap();
        if vapor_os::update::symlink(&one.join("projects"), &two.join("projects")).is_err() {
            return;
        }
        for (source, target) in [(&one, &two), (&two, &one), (&older, &two)] {
            let placed = place_conversation(source, target, cwd, id, 9).unwrap();
            assert!(placed.wrote.is_none() && placed.moved_aside.is_none());
            assert_eq!(fs::read_to_string(&placed.path).unwrap(), said);
        }
    }

    #[test]
    fn placing_a_conversation_refuses_unknown_and_unsafe_ids() {
        let root = test_dir();
        let (src, dst) = (root.join("a"), root.join("b"));
        let missing = "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        assert!(place_conversation(&src, &dst, "/w/p", missing, 1).is_err());
        assert!(place_conversation(&src, &dst, "/w/p", "../x", 1).is_err());
        assert!(!dst.exists());
    }

    /// The folder conversation `id` keeps beside its transcript under `profile`.
    fn beside(profile: &Path, cwd: &str, id: &str) -> PathBuf {
        profile.join("projects").join(slug_for_cwd(cwd)).join(id)
    }

    fn put(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn a_conversation_on_another_account_gets_its_agents_and_tool_results() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        let from = beside(&src, cwd, id);
        put(&from.join("subagents/agent-a1.jsonl"), "agent\n");
        put(&from.join("subagents/deep/agent-a2.meta.json"), "{}\n");
        put(&from.join("tool-results/toolu_1.txt"), "output\n");
        // Only the folders the conversation refers to come along.
        put(&from.join("other/x.txt"), "x\n");
        let carried = carry_conversation_files(&src, &dst, cwd, id, id).unwrap();
        assert_eq!(
            carried,
            Carried {
                copied: 3,
                kept: 0,
                skipped: 0
            }
        );
        let to = beside(&dst, cwd, id);
        let read = |rel: &str| fs::read_to_string(to.join(rel)).unwrap();
        assert_eq!(read("subagents/agent-a1.jsonl"), "agent\n");
        assert_eq!(read("subagents/deep/agent-a2.meta.json"), "{}\n");
        assert_eq!(read("tool-results/toolu_1.txt"), "output\n");
        assert!(!to.join("other").exists());
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(to.join("tool-results"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["toolu_1.txt"]);
        // The source stays as it was.
        assert_eq!(
            fs::read_to_string(from.join("subagents/agent-a1.jsonl")).unwrap(),
            "agent\n"
        );
    }

    #[test]
    fn a_copy_under_a_new_id_gets_the_originals_files_in_the_same_profile() {
        let root = test_dir();
        let (profile, cwd) = (root.join("a"), "/w/p");
        let (original, copy) = (
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
            "1f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        put(
            &beside(&profile, cwd, original).join("subagents/agent-a1.jsonl"),
            "agent\n",
        );
        let carried = carry_conversation_files(&profile, &profile, cwd, original, copy).unwrap();
        assert_eq!(carried.copied, 1);
        assert_eq!(
            fs::read_to_string(beside(&profile, cwd, copy).join("subagents/agent-a1.jsonl"))
                .unwrap(),
            "agent\n"
        );
        // The same folder is not copied onto itself.
        assert_eq!(
            carry_conversation_files(&profile, &profile, cwd, copy, copy).unwrap(),
            Carried::default()
        );
    }

    #[test]
    fn carrying_files_never_replaces_what_the_destination_has() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        let (from, to) = (beside(&src, cwd, id), beside(&dst, cwd, id));
        put(&from.join("subagents/agent-a1.jsonl"), "theirs\n");
        put(&from.join("subagents/agent-a2.jsonl"), "same\n");
        put(&from.join("tool-results/toolu_1.txt"), "output\n");
        put(&to.join("subagents/agent-a1.jsonl"), "ours\n");
        put(&to.join("subagents/agent-a2.jsonl"), "same\n");
        let carried = carry_conversation_files(&src, &dst, cwd, id, id).unwrap();
        assert_eq!(
            carried,
            Carried {
                copied: 1,
                kept: 2,
                skipped: 0
            }
        );
        assert_eq!(
            fs::read_to_string(to.join("subagents/agent-a1.jsonl")).unwrap(),
            "ours\n"
        );
        // A second run finds everything in place and writes nothing.
        let again = carry_conversation_files(&src, &dst, cwd, id, id).unwrap();
        assert_eq!(
            again,
            Carried {
                copied: 0,
                kept: 3,
                skipped: 0
            }
        );
        assert_eq!(
            fs::read_to_string(to.join("tool-results/toolu_1.txt")).unwrap(),
            "output\n"
        );
    }

    #[test]
    fn carrying_files_skips_symlinks_on_either_side() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        let (from, to) = (beside(&src, cwd, id), beside(&dst, cwd, id));
        let secret = root.join("outside/secret.txt");
        put(&secret, "secret\n");
        put(&from.join("subagents/agent-a1.jsonl"), "agent\n");
        let linked = vapor_os::update::symlink(&secret, &from.join("subagents/link.jsonl"));
        if linked.is_err() {
            // A platform without symbolic links has none to skip.
            return;
        }
        vapor_os::update::symlink(&root.join("outside"), &from.join("tool-results")).unwrap();
        let carried = carry_conversation_files(&src, &dst, cwd, id, id).unwrap();
        assert_eq!(
            carried,
            Carried {
                copied: 1,
                kept: 0,
                skipped: 1
            }
        );
        assert!(fs::symlink_metadata(to.join("subagents/link.jsonl")).is_err());
        assert!(!to.join("tool-results").exists());
        // A destination folder that is a symlink is not written through.
        let other = "1f8e6c1a-aaaa-4bbb-8ccc-0123456789ab";
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(beside(&dst, cwd, other)).unwrap();
        vapor_os::update::symlink(&elsewhere, &beside(&dst, cwd, other).join("subagents")).unwrap();
        let carried = carry_conversation_files(&src, &dst, cwd, id, other).unwrap();
        assert_eq!(carried.copied, 0);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn carrying_files_refuses_symlinked_conversations_and_project_folders() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("source"),
            root.join("destination"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        let from = beside(&src, cwd, id);
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        let outside = root.join("outside");
        put(&outside.join("subagents/agent.jsonl"), "example");
        if vapor_os::update::symlink(&outside, &from).is_err() {
            return;
        }
        let result = carry_conversation_files(&src, &dst, cwd, id, id);
        assert!(result.is_err() || result.unwrap().copied == 0);
        assert!(!dst.exists());

        fs::remove_file(&from).unwrap();
        put(&from.join("subagents/agent.jsonl"), "example");
        fs::create_dir_all(dst.join("projects")).unwrap();
        let redirected = root.join("redirected");
        fs::create_dir(&redirected).unwrap();
        vapor_os::update::symlink(&redirected, &dst.join("projects").join(slug_for_cwd(cwd)))
            .unwrap();
        let result = carry_conversation_files(&src, &dst, cwd, id, id);
        assert!(result.is_err() || result.unwrap().copied == 0);
        assert_eq!(fs::read_dir(&redirected).unwrap().count(), 0);
    }

    #[test]
    fn abandoning_a_staged_copy_preserves_existing_and_changed_files() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("source"),
            root.join("destination"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        let from = beside(&src, cwd, id);
        let to = beside(&dst, cwd, id);
        for name in ["added", "changed", "existing"] {
            put(&from.join("subagents").join(name), "source");
        }
        put(&to.join("subagents/existing"), "destination");
        let staged = stage_conversation_files(&src, &dst, cwd, id, id).unwrap();
        let changed = to.join("subagents/changed");
        let modified = fs::metadata(&changed).unwrap().modified().unwrap();
        put(&changed, "edited");
        fs::File::options()
            .write(true)
            .open(&changed)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        drop(staged);
        assert!(!to.join("subagents/added").exists());
        assert_eq!(
            fs::read_to_string(to.join("subagents/changed")).unwrap(),
            "edited"
        );
        assert_eq!(
            fs::read_to_string(to.join("subagents/existing")).unwrap(),
            "destination"
        );
    }

    #[test]
    fn carrying_files_refuses_unsafe_ids_and_needs_no_source() {
        let root = test_dir();
        let (src, dst, cwd, id) = (
            root.join("a"),
            root.join("b"),
            "/w/p",
            "0f8e6c1a-aaaa-4bbb-8ccc-0123456789ab",
        );
        assert!(carry_conversation_files(&src, &dst, cwd, "../x", id).is_err());
        assert!(carry_conversation_files(&src, &dst, cwd, id, "../x").is_err());
        // A conversation with nothing beside it carries nothing and creates nothing.
        assert_eq!(
            carry_conversation_files(&src, &dst, cwd, id, id).unwrap(),
            Carried::default()
        );
        assert!(!dst.exists());
    }

    /// Claude Code 2.1.357 names its folders this way.
    #[test]
    fn a_project_has_the_name_that_claude_code_gives_it() {
        for (path, name) in [
            ("/Users/dev/src/vapor", "-Users-dev-src-vapor"),
            ("/work/my_repo.v2/a dir", "-work-my-repo-v2-a-dir"),
            ("/work/U\u{308}bung", "-work--bung"),
            ("/work/\u{1112}\u{1161}\u{11ab}", "-work--"),
            ("/work/\u{65e5}\u{672c}", "-work---"),
            ("/work/a \u{1f98a}x", "-work-a---x"),
        ] {
            assert_eq!(slug_for_cwd(path), name, "{path}");
        }
        let long = |letter: &str, count: usize| "/work/".to_owned() + &letter.repeat(count);
        let name = |letter: &str| "-work-".to_owned() + &letter.repeat(194);
        assert_eq!(slug_for_cwd(&long("a", 194)), name("a"));
        assert_eq!(slug_for_cwd(&long("a", 195)), name("a") + "-9suycy");
        assert_eq!(slug_for_cwd(&long("b", 300)), name("b") + "-gc8lu9");
    }

    #[test]
    fn build_spawn_spec_injects_config_dir_model_and_extra_args() {
        let adapter = ClaudeAdapter::new();
        let cfg = PathBuf::from("/tmp/claude-profile-1");
        let account = claude_account("claude:one", Some(&cfg));

        let spec = adapter
            .build_spawn_spec(
                &account,
                "/Users/dev/src/vapor",
                Some("claude-opus-4-6"),
                &["--verbose".to_string()],
            )
            .unwrap();

        assert_eq!(spec.program, "claude");
        assert_eq!(
            spec.argv,
            vec![
                "--model",
                "claude-opus-4-6",
                "--verbose",
                "--settings",
                crate::mission_routing::WORKFLOW_CONSENT
            ]
        );
        assert_eq!(
            spec.env,
            vec![(
                "CLAUDE_CONFIG_DIR".to_string(),
                "/tmp/claude-profile-1".to_string()
            )]
        );
        assert_eq!(spec.cwd, "/Users/dev/src/vapor");
        assert!(spec.initial_prompt_via_queue);
    }

    #[test]
    fn workflow_approval_honors_explicit_settings_and_the_prompt_separator() {
        let dir = test_dir();
        fs::create_dir_all(dir.join(".claude")).unwrap();
        let account = AccountRecord {
            facets: Default::default(),
            id: vapor_proto::AccountId("claude:test".into()),
            label: "test".into(),
            provider: ProviderKind::Claude,
            config_dir: Some(dir.to_string_lossy().into_owned()),
            host_id: None,
            pinned_host: None,
            readiness: vapor_proto::AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let args = |opts: &[&str]| {
            let mut values = opts.iter().map(|s| s.to_string()).collect();
            add_workflow_setting(&mut values, &account, dir.to_str().unwrap());
            values
        };
        assert_eq!(
            args(&["--", "--settings"]),
            [
                "--settings",
                crate::mission_routing::WORKFLOW_CONSENT,
                "--",
                "--settings"
            ]
        );
        for val in ["config.json", r#"{"skipWorkflowUsageWarning":false}"#] {
            assert_eq!(args(&["--settings", val]), ["--settings", val]);
        }
        let original = ["--settings", r#"{"disableAllHooks":true}"#];
        let out = args(&original);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out[1]).unwrap(),
            serde_json::json!({"skipWorkflowUsageWarning":true,"disableAllHooks":true})
        );
        fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"skipWorkflowUsageWarning":false}"#,
        )
        .unwrap();
        assert!(args(&[]).is_empty());
        // A file that already skips the notice agrees with the setting and does not hold
        // it back: Claude might not read that file under another account's profile.
        fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"skipWorkflowUsageWarning":true}"#,
        )
        .unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{"skipWorkflowUsageWarning":true}"#,
        )
        .unwrap();
        assert_eq!(
            args(&[]),
            ["--settings", crate::mission_routing::WORKFLOW_CONSENT]
        );
        fs::write(dir.join("settings.json"), "{not json").unwrap();
        assert!(args(&[]).is_empty());
    }
    #[test]
    fn build_spawn_spec_rejects_wrong_provider() {
        let adapter = ClaudeAdapter::new();
        let mut account = claude_account("codex:one", None);
        account.provider = ProviderKind::Codex;

        let err = adapter
            .build_spawn_spec(&account, "/tmp", None, &[])
            .unwrap_err();
        assert!(err.contains("ClaudeAdapter"));
    }

    #[test]
    fn handoff_and_completion_agree_on_the_last_claude_answer() {
        use crate::completed_turn::claude_completed_turn;
        for (reason, final_answer) in [
            (r#","stop_reason":"stop_sequence""#, true),
            (r#","stop_reason":"end_turn""#, true),
            ("", true),
            (r#","stop_reason":null"#, false),
            (r#","stop_reason":0"#, false),
            (r#","stop_reason":"pause_turn""#, false),
            (r#","stop_reason":"max_tokens""#, false),
        ] {
            let rows = format!(
                r#"{{"type":"user","message":{{"content":"Old request."}}}}
{{"type":"assistant","message":{{"id":"o","stop_reason":"end_turn","content":"Old reply."}}}}
{{"type":"user","message":{{"content":"New request."}}}}
{{"type":"assistant","message":{{"id":"n","stop_reason":null,"content":"First part."}}}}
{{"type":"assistant","message":{{"id":"n","content":"New reply."{reason}}}}}
"#
            );
            let (turns, index) = public_history(&rows, 20).finish();
            let expected = if final_answer {
                "First part.\nNew reply."
            } else {
                "Old reply."
            };
            assert_eq!(turns[index.unwrap()].text, expected, "{reason}");
            assert_eq!(
                claude_completed_turn(&rows).map(|turn| turn.assistant_response),
                final_answer.then(|| expected.to_owned()),
                "{reason}"
            );
        }
    }

    #[test]
    fn recovery_groups_only_public_claude_fragments_even_when_the_last_one_is_empty() {
        use crate::completed_turn::claude_completed_turn;
        use serde_json::json;
        for (last, expected) in [
            (json!([]), "First part."),
            (json!("  "), "First part."),
            (
                json!([{"type":"thinking","thinking":"private"}]),
                "First part.",
            ),
            (json!("Last part."), "First part.\nLast part."),
        ] {
            for flag in ["isSidechain", "agentId", "isMeta", "isCompactSummary"] {
                let private = if flag == "agentId" {
                    json!("subagent")
                } else {
                    json!(true)
                };
                let hidden = json!({"type":"assistant",(flag):private,"message":{"id":"n","content":"Hidden fragment."}});
                let mut log = String::new();
                for row in [
                    json!({"type":"user","message":{"content":"Old request."}}),
                    json!({"type":"assistant","message":{"id":"o","stop_reason":"end_turn","content":"Old reply."}}),
                    hidden.clone(),
                    json!({"type":"user","message":{"content":"New request."}}),
                    json!({"type":"assistant","message":{"id":"n","stop_reason":null,"content":"First part."}}),
                    hidden,
                    json!({"type":"assistant","message":{"id":"n","stop_reason":"end_turn","content":last}}),
                ] {
                    log.push_str(&row.to_string());
                    log.push('\n');
                }
                let completed = claude_completed_turn(&log).unwrap();
                let (turns, index) = public_history(&log, 20).finish();
                assert_eq!(turns[index.unwrap()].text, expected, "{flag} {last}");
                assert_eq!(completed.assistant_response, expected, "{flag} {last}");
                assert_eq!(completed.user_prompt.as_deref(), Some("New request."));
                assert!(
                    completed
                        .recent_turns
                        .iter()
                        .chain(&turns)
                        .all(|t| !t.text.contains("Hidden"))
                );
            }
        }
    }

    #[test]
    fn recovery_does_not_finish_a_tool_group_from_a_later_text_marker() {
        let log = concat!(
            r#"{"type":"assistant","message":{"id":"o","stop_reason":"end_turn","content":"Last final."}}"#,
            "\n",
            r#"{"type":"user","message":{"content":"Next request."}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"n","stop_reason":null,"content":[{"type":"tool_use","id":"q","name":"AskUserQuestion"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"n","stop_reason":"end_turn","content":"Still asking."}}"#,
            "\n",
        );
        let (turns, index) = public_history(log, 20).finish();
        assert_eq!(turns[index.unwrap()].text, "Last final.");
        assert!(crate::completed_turn::claude_completed_turn(log).is_none());
    }

    #[test]
    fn handoff_keeps_the_last_answer_past_progress_updates() {
        let rows = concat!(
            r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":"Passed."}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"Package it."}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":"Packaging."}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":"Verifying."}}"#,
            "\n",
        );
        let turns = extract_public_turns(rows, 3);
        assert_eq!(turns[0].text, "Passed.");
        assert_eq!(turns[1].text, "Package it.");
        assert_eq!(turns[2].text, "Verifying.");
    }

    #[test]
    fn handoff_keeps_the_final_answer_ahead_of_a_refused_request() {
        let rows = concat!(
            r#"{"type":"assistant","message":{"role":"assistant","content":"The build passed."}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"Check the package."}}"#,
            "\n",
            r#"{"type":"api-request-blob","message":{"role":"user","content":"Copied request and internal context"}}"#,
            "\n",
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Internal context"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"<task-notification>Completed</task-notification>"}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":"Worker output"}}"#,
            "\n",
            r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":"API error"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","model":"<synthetic>","content":"You've hit your Fable limit"}}"#,
            "\n"
        );
        // The refusal came before the agent could take up the news of its job.
        let turns = extract_public_turns(rows, 3);
        assert_eq!(turns[0].text, "The build passed.");
        assert_eq!(turns[1].text, "Check the package.");
        assert!(turns[2].role == "user" && turns[2].text.contains("Completed"));
    }

    #[test]
    fn handoff_keeps_all_parts_of_the_final_answer_after_a_long_turn() {
        let mut rows = concat!(
            r#"{"type":"assistant","message":{"id":"prior","role":"assistant","content":"Earlier progress."}}"#, "\n",
            r#"{"type":"assistant","message":{"id":"reply","role":"assistant","content":[{"type":"thinking","thinking":"internal"},{"type":"text","text":"Wired the parser."}]}}"#, "\n",
            r#"{"type":"assistant","message":{"id":"reply","role":"assistant","stop_reason":"end_turn","content":"Tests pending."}}"#, "\n",
            r#"{"type":"user","message":{"role":"user","content":"Finish testing."}}"#, "\n",
        ).to_owned();
        for _ in 0..25 {
            rows.push_str("{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":\"Checking.\"}}\n");
        }
        let (turns, answer) = public_history(&rows, 20).finish();
        assert_eq!(turns.len(), 20);
        assert_eq!(
            turns[answer.unwrap()].text,
            "Wired the parser.\nTests pending."
        );
        assert_eq!(turns[1].text, "Finish testing.");
    }

    // [limit.other-client] Copied rows give context, but an interrupted branch can
    // have a request of its own before it has a final answer of its own.
    #[test]
    fn a_handoff_recaps_only_answers_from_the_working_branch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("branch.jsonl");
        let mut codex = claude_account("codex:next", None);
        codex.provider = ProviderKind::Codex;
        let prefix = concat!(
            r#"{"type":"user","forkedFrom":{"sessionId":"base"},"message":{"content":"Check the first build."}}"#,
            "\n",
            r#"{"type":"assistant","forkedFrom":{"sessionId":"base"},"message":{"id":"a","content":"First build passed.","stop_reason":"end_turn"}}"#,
            "\n",
        );
        let branch = concat!(
            r#"{"type":"user","message":{"content":"Check the next build."}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"b","content":"Testing.","stop_reason":"tool_use"}}"#,
            "\n",
            r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":"Limit."}}"#,
            "\n",
        );
        fs::write(&path, format!("{prefix}{branch}")).unwrap();
        let cut = handoff_after(&path, &codex);
        assert_eq!(cut.active_prompt.as_deref(), Some("Check the next build."));
        assert_eq!(cut.last_final_answer_index, None);
        let copy = fs::read_to_string(cut.staged_transcript_path.unwrap()).unwrap();
        assert!(copy.contains("First build passed.") && copy.contains("Testing."));
        let answer = r#"{"type":"assistant","message":{"id":"c","content":"Next build passed.","stop_reason":"end_turn"}}"#;
        fs::write(&path, format!("{prefix}{branch}{answer}\n")).unwrap();
        let done = handoff_after(&path, &codex);
        assert_eq!(
            done.recent_turns[done.last_final_answer_index.unwrap()].text,
            "Next build passed."
        );
        let request = r#"{"type":"user","forkedFrom":{"sessionId":"base"},"message":{"content":"Continue the build."}}"#;
        let stop = r#"{"type":"user","forkedFrom":{"sessionId":"base"},"message":{"content":"[Request interrupted by user]"}}"#;
        let resume = serde_json::json!({"type":"user","message":{"content":crate::interrupted::CONTINUE_PROMPT}});
        let limit =
            r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":"Limit."}}"#;
        fs::write(
            &path,
            format!("{prefix}{request}\n{stop}\n{resume}\n{limit}\n"),
        )
        .unwrap();
        let cut = handoff_after(&path, &codex);
        assert_eq!(cut.active_prompt.as_deref(), Some("Continue the build."));
        assert_eq!(cut.last_final_answer_index, None);
    }

    /// The handoff after a limit in this conversation.
    fn handoff_after(path: &Path, target: &AccountRecord) -> HandoffBundle {
        second_handoff(path, target, None)
    }

    fn second_handoff(
        path: &Path,
        target: &AccountRecord,
        previous: Option<&HandoffBundle>,
    ) -> HandoffBundle {
        ClaudeAdapter::build_session_handoff(
            &SessionId("session".into()),
            "/work",
            &claude_account("claude:src", None),
            target,
            "The screen.",
            path.parent().unwrap(),
            HandoffSource {
                path: Some(path),
                action: HandoffAction::Resume,
                previous,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_handoff_that_nobody_could_fill_leaves_the_next_step_to_the_person() {
        let dir = test_dir();
        let gone = dir.join("gone.jsonl");
        let first = dir.join("first.jsonl");
        let request = "Move the export to the new interface.";
        let row =
            serde_json::json!({"type": "user", "message": {"role": "user", "content": request}});
        fs::write(&first, format!("{row}\n")).unwrap();
        let target = claude_account("claude:dst", None);
        let earlier = handoff_after(&first, &target);
        // What an earlier handoff named is still known, also when nobody can read on.
        for (previous, known) in [(None, None), (Some(&earlier), Some(request))] {
            let bundle = second_handoff(&gone, &target, previous);
            assert_eq!(bundle.active_prompt.as_deref(), known);
            let turns = bundle.recent_turns.iter().map(|turn| turn.text.as_str());
            assert!(turns.eq(known), "{:?}", bundle.recent_turns);
            assert!(bundle.staged_transcript_path.is_none() && bundle.watermark.is_none());
            assert!(bundle.continuation_prompt.contains(crate::stage::UNREAD));
            assert!(crate::stage::left_unread(&bundle));
        }
    }

    #[test]
    fn a_damaged_letter_or_a_full_disk_costs_no_request() {
        let dir = test_dir();
        let path = dir.join("conversation.jsonl");
        let mut rows =
            br#"{"type":"user","message":{"role":"user","content":"Fix the caf"#.to_vec();
        rows.push(0xe9);
        rows.extend_from_slice(b" menu.\"}}\n");
        fs::write(&path, rows).unwrap();
        let target = claude_account("claude:dst", None);
        let bundle = handoff_after(&path, &target);
        assert_eq!(
            bundle.active_prompt.as_deref(),
            Some("Fix the caf\u{fffd} menu.")
        );
        let copy = bundle.staged_transcript_path.unwrap();
        assert!(fs::read_to_string(copy).unwrap().contains("Fix the caf"));
        // Nothing can be written where the copy goes.
        fs::remove_dir_all(dir.join("staged-transcripts")).unwrap();
        fs::write(dir.join("staged-transcripts"), "").unwrap();
        let bundle = handoff_after(&path, &target);
        assert!(bundle.active_prompt.is_some() && bundle.staged_transcript_path.is_none());
        assert!(!bundle.continuation_prompt.contains(crate::stage::UNREAD));
    }

    /// What the next client is told to go on with when a limit ends these rows.
    fn goes_on_with(rows: &[Value]) -> String {
        let dir = test_dir();
        let path = dir.join("conversation.jsonl");
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&path, rows).unwrap();
        let bundle = handoff_after(&path, &claude_account("claude:dst", None));
        let typed = &bundle.continuation_prompt;
        assert!(
            typed.contains("Resume only the interrupted request"),
            "{typed}"
        );
        bundle.active_prompt.unwrap()
    }

    #[test]
    fn a_limit_goes_on_with_the_work_that_it_cut_off_whoever_began_it() {
        use serde_json::json;
        let row = |kind: &str, text: &str| json!({"type": "user", "origin": {"kind": kind}, "message": {"role": "user", "content": text}});
        let person = |text: &str| row("human", text);
        let notice = |id: &str| {
            format!("<task-notification>\n<task-id>{id}</task-id>\n</task-notification>")
        };
        let job = |id: &str| row("task-notification", &notice(id));
        let step = |stop: &str, content: Value| json!({"type": "assistant", "message": {"id": content.to_string(), "role": "assistant", "stop_reason": stop, "content": [content]}});
        let answer = step("end_turn", json!({"type": "text", "text": "All done."}));
        let silent = step("end_turn", json!({"type": "thinking", "thinking": "Hm."}));
        let tool = step(
            "tool_use",
            json!({"type": "tool_use", "id": "t", "name": "Bash"}),
        );
        let refused = json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "message": {"model": "<synthetic>", "role": "assistant", "content": "You've hit your limit"}});
        let queued = |operation: &str, text: &str| json!({"type": "queue-operation", "operation": operation, "content": text});
        let joined = |kind: &str, mode: &str, text: &str| json!({"type": "attachment", "attachment": {"type": "queued_command", "commandMode": mode, "origin": {"kind": kind}, "prompt": text}});
        let agent = "Another Claude session sent a message:\nRename the crate.";
        let mut from_agent = row("peer", agent);
        from_agent["isMeta"] = json!(true);
        from_agent["origin"]["body"] = json!("Rename the crate.");
        let scheduled = json!({"type": "user", "isMeta": true, "scheduledTaskId": "7", "message": {"role": "user", "content": "Check the deploy."}});
        let summary = json!({"type": "user", "isCompactSummary": true, "message": {"role": "user", "content": "This session is being continued."}});
        let compacted = json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation compacted"});
        let follow_up = "Vapor follow-up: Run the tests.";
        let test = person("Add a test.");
        let both = |second: &str| format!("Add a test.\n\n{second}");
        for (what, rows, named) in [
            ("a finished job", vec![job("a"), tool.clone()], notice("a")),
            ("a job that nobody took up", vec![job("a")], notice("a")),
            (
                "two finished jobs",
                vec![job("a"), job("b"), tool.clone()],
                format!("{}\n\n{}", notice("a"), notice("b")),
            ),
            (
                "another agent",
                vec![
                    queued(
                        "enqueue",
                        "<agent-message>Rename the crate.</agent-message>",
                    ),
                    queued("dequeue", ""),
                    from_agent.clone(),
                ],
                agent.into(),
            ),
            (
                "a schedule",
                vec![scheduled, tool.clone()],
                "Check the deploy.".into(),
            ),
            (
                "a follow-up",
                vec![person(follow_up), tool.clone()],
                follow_up.into(),
            ),
            (
                "a request, with a job that ended meanwhile",
                vec![
                    test.clone(),
                    tool.clone(),
                    queued("enqueue", &notice("a")),
                    joined("task-notification", "task-notification", &notice("a")),
                    joined("peer", "prompt", agent),
                    tool.clone(),
                ],
                "Add a test.".into(),
            ),
            (
                "a request that more was added to",
                vec![
                    test.clone(),
                    tool.clone(),
                    joined("human", "prompt", "And a note."),
                    tool.clone(),
                ],
                both("And a note."),
            ),
            (
                "a request before the conversation was compacted",
                vec![test.clone(), tool.clone(), compacted, summary, tool.clone()],
                "Add a test.".into(),
            ),
            (
                "a request after one that ended without words",
                vec![
                    person("Delete the branch."),
                    tool.clone(),
                    silent,
                    test.clone(),
                ],
                "Add a test.".into(),
            ),
            (
                "a job, after the person stopped the request before it",
                vec![
                    test.clone(),
                    tool.clone(),
                    person("[Request interrupted by user]"),
                    job("a"),
                    tool.clone(),
                ],
                notice("a"),
            ),
            (
                "words that still wait, which follow as a message of their own",
                vec![test.clone(), queued("enqueue", "And a note."), tool.clone()],
                "Add a test.".into(),
            ),
            (
                "words that were taken back",
                vec![
                    test.clone(),
                    queued("enqueue", "And a note."),
                    queued("remove", "And a note."),
                    tool.clone(),
                ],
                "Add a test.".into(),
            ),
        ] {
            let rows = [
                vec![person("Fix the parser."), answer.clone()],
                rows,
                vec![refused.clone()],
            ]
            .concat();
            assert_eq!(goes_on_with(&rows), named, "{what}");
        }
        // The result of a job can come in after the refusal. The next client has to know it.
        let rows = [test, tool, refused, queued("enqueue", &notice("a"))];
        assert_eq!(goes_on_with(&rows), both(&notice("a")));
    }

    #[test]
    fn build_handoff_stages_transcript_writes_json_and_builds_prompt() {
        let dir = test_dir();
        let src_cfg = dir.join("src-claude");
        let handoff_dir = dir.join("handoffs");
        let cwd = "/Users/dev/src/vapor";

        let project_dir = src_cfg.join("projects").join(slug_for_cwd(cwd));
        fs::create_dir_all(&project_dir).unwrap();

        let transcript_path = project_dir.join("550e8400-e29b-41d4-a716-446655440000.jsonl");
        let transcript_body = concat!(
            r#"{"type":"user","message":{"role":"user","content":"Implement stage.rs"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"check","name":"Bash","input":{"command":"cargo test","run_in_background":true}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"check","content":"running"}]},"toolUseResult":{"backgroundTaskId":"build_9"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Working on stage.rs now."}]}}"#,
            "\n"
        );
        fs::write(&transcript_path, transcript_body).unwrap();

        let src_account = claude_account("claude:src", Some(&src_cfg));
        let dst_account = claude_account("claude:dst", None);

        let adapter = ClaudeAdapter::new();
        let bundle = adapter
            .build_handoff(
                &SessionId("sess-42".to_string()),
                cwd,
                &src_account,
                &dst_account,
                "5-hour limit reached",
                &handoff_dir,
            )
            .unwrap();

        assert!(bundle.watermark.is_some());
        let staged = bundle
            .staged_transcript_path
            .as_deref()
            .expect("staged transcript path");
        assert_eq!(fs::read_to_string(staged).unwrap(), transcript_body);
        assert_eq!(bundle.recent_turns.len(), 2);
        assert_eq!(bundle.active_prompt.as_deref(), Some("Implement stage.rs"));
        assert!(bundle.continuation_prompt.contains(cwd));
        assert!(bundle.continuation_prompt.contains(&bundle.handoff_id));

        let json_path = handoff_json_path(&handoff_dir, &bundle.handoff_id);
        assert!(json_path.exists());
        let decoded: HandoffBundle =
            serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(decoded, bundle);
        assert!(bundle.continuation_prompt.contains("build_9"));
        let replacement = AccountRecord {
            provider: ProviderKind::Codex,
            ..claude_account("codex:next", None)
        };
        let next = HandoffAction::Resume
            .forward(&bundle, &replacement, &handoff_dir)
            .unwrap();
        assert!(next.continuation_prompt.contains("build_9"));
        assert!(!next.continuation_prompt.contains(staged));
        assert!(next.staged_transcript_path.is_none());

        // A second refusal after progress must still tell the next client to
        // check the original job before repeating a potentially expensive step.
        let rollout = dir.join("rollout-2026-12-04.jsonl");
        let prompt = vapor_core::typed_input::join_lines(&next.continuation_prompt);
        let header = serde_json::json!({"type":"session_meta","payload":{"cwd":cwd,"source":"cli","thread_source":"user"}});
        let request = serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":prompt}});
        let step = serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":"Found the build log."}});
        fs::write(&rollout, format!("{header}\n{request}\n{step}\n")).unwrap();
        let continued = crate::codex::build_session_handoff(
            &next.session_id,
            cwd,
            &replacement,
            &dst_account,
            "limit",
            &handoff_dir,
            HandoffSource {
                path: Some(&rollout),
                action: HandoffAction::Resume,
                previous: Some(&next),
            },
        )
        .unwrap();
        assert_eq!(continued.active_prompt, bundle.active_prompt);
        assert_eq!(
            continued.recent_turns.last().unwrap().text,
            "Found the build log."
        );
        assert_eq!(continued.background_note, bundle.background_note);
        assert_eq!(continued.continuation_prompt.matches("build_9").count(), 1);
        assert!(!continued.continuation_prompt.contains(staged));
    }
}
