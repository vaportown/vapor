// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which files tell what a conversation used.
//!
//! The agents that a conversation starts write files of their own. Claude Code keeps them in a
//! folder beside the conversation. Codex keeps everything of a day in one folder, and the
//! first line of each file says which conversation it helps.

use super::{Answer, Place, Writer};
use crate::claude_usage::civil_from_days;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Whoever reads a file, and how far they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reader {
    pub writer: Writer,
    /// The ID of the conversation in the file. For an agent of Claude Code, the one of the
    /// conversation that started it.
    pub own: String,
    place: Place,
}

impl Reader {
    pub fn new(writer: Writer, own: &str) -> Self {
        Self {
            writer,
            own: own.into(),
            place: Place::default(),
        }
    }

    /// The byte up to which the file was read.
    pub fn at(&self) -> u64 {
        self.place.at
    }

    /// [sessions.live] Can a chart keep its earlier answers when a file grows?
    /// Check the same bytes that would make the next read start over. Grok
    /// replaces the entire document, so every change needs a fresh chart.
    pub fn can_resume(&self, path: &Path) -> bool {
        self.writer != Writer::Grok
            && open_record(path)
                .and_then(|mut file| self.place.before(&mut file))
                .is_ok_and(|mark| mark == self.place.mark)
    }

    /// The latest evidence of each helper here. Its own file may have newer evidence.
    pub fn agents(&self) -> impl Iterator<Item = super::Agent> + '_ {
        self.place.agents.latest.iter().copied()
    }

    /// Codex writes a rollout in `sessions/<year>/<month>/<day>` for each login.
    pub fn codex_sessions<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        if self.writer == Writer::Codex {
            path.ancestors().nth(4)
        } else {
            None
        }
    }

    /// Reads on, for about `limit` bytes. Says what models answered, and whether more is left.
    pub fn read(&mut self, path: &Path, limit: u64) -> io::Result<(Vec<Answer>, bool)> {
        self.scan(path, limit, true)
    }

    /// [sessions.live] The chart has a separate cursor. It needs the same
    /// answers, but the meter already tracks helper activity for each login.
    pub fn read_usage(&mut self, path: &Path, limit: u64) -> io::Result<(Vec<Answer>, bool)> {
        self.scan(path, limit, false)
    }

    fn scan(
        &mut self,
        path: &Path,
        limit: u64,
        track_agents: bool,
    ) -> io::Result<(Vec<Answer>, bool)> {
        let mut file = open_record(path)?;
        let (mut answers, more) =
            self.place
                .scan(&mut file, self.writer, &self.own, limit, track_agents)?;
        // Only an older Claude Code leaves out the calls that shorten a conversation.
        let shortened = |a: &Answer| a.tokens.is_none() && a.model.is_empty();
        if self.writer == Writer::Claude && answers.iter().any(shortened) {
            let its = |at: &&Path| at.file_stem().is_some_and(|name| name == self.own.as_str());
            let folder = path.ancestors().find(its).map(|at| at.with_extension(""));
            if folder.is_some_and(|at| at.join("subagents/model-calls").join(CALLS).is_file()) {
                answers.retain(|a| !shortened(a));
            }
        }
        Ok((answers, more))
    }
}

/// A pipe can replace a transcript after discovery. Open without waiting for
/// a writer, then check the file we actually opened.
fn open_record(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// The file with the calls that shorten a conversation of Claude Code.
const CALLS: &str = "calls.jsonl.record";
/// The first line of a rollout holds the instructions, so it can be long.
const HEAD: u64 = 4 << 20;
/// A folder can get another file in the moment in which it was listed.
const MOMENT: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
struct Folder {
    changed: Option<SystemTime>,
    folders: Vec<PathBuf>,
}

/// The new files for each conversation in one Codex login.
type Rollouts = HashMap<String, Vec<(PathBuf, String)>>;

/// Finds the files of the agents that conversations started. It remembers every folder, so one
/// in which nothing changed costs one look.
#[derive(Debug, Default)]
pub struct Helpers {
    folders: HashMap<PathBuf, Folder>,
    known: HashSet<PathBuf>,
    /// A login switch can leave the same conversation ID in two sessions folders.
    rollouts: HashMap<PathBuf, Rollouts>,
}

impl Helpers {
    /// The files below `root`, from the folders that changed since the last time.
    fn news(&mut self, root: PathBuf) -> Vec<PathBuf> {
        let (mut news, mut folders) = (Vec::new(), vec![root]);
        while let Some(at) = folders.pop() {
            let Ok(changed) = at.metadata().and_then(|meta| meta.modified()) else {
                continue;
            };
            let folder = self.folders.entry(at.clone()).or_default();
            if folder.changed != Some(changed) {
                let past = changed.elapsed().is_ok_and(|age| age > MOMENT);
                folder.changed = past.then_some(changed);
                folder.folders.clear();
                for entry in std::fs::read_dir(&at).into_iter().flatten().flatten() {
                    match entry.file_type() {
                        Ok(kind) if kind.is_dir() => folder.folders.push(entry.path()),
                        Ok(kind) if kind.is_file() => news.push(entry.path()),
                        _ => {}
                    }
                }
            }
            folders.extend(folder.folders.iter().cloned());
        }
        news
    }

    /// Looks for what Codex began to write in this `sessions` folder since then, in Unix
    /// seconds.
    pub fn rollouts(&mut self, sessions: &Path, since: u64, now: u64) {
        let day = |at: u64| i64::try_from(at / 86_400).unwrap_or(0);
        // Which day it is depends on the time zone.
        for day in day(since) - 1..=day(now) + 1 {
            let (year, month, day) = civil_from_days(day);
            let folder = sessions.join(format!("{year}/{month:02}/{day:02}"));
            for path in self.news(folder.clone()) {
                if path.extension().is_none_or(|end| end != "jsonl") || self.known.contains(&path) {
                    continue;
                }
                if let Some((of, own)) = head(&path) {
                    let login = self.rollouts.entry(sessions.to_owned()).or_default();
                    let its = login.entry(of).or_default();
                    its.push((path.clone(), own));
                    self.known.insert(path);
                } else {
                    // Codex is still at its first line, so look again.
                    self.folders.remove(&folder);
                }
            }
        }
    }

    /// The files of a conversation's agents that are new since the last time.
    pub fn of(&mut self, path: &Path, reader: &Reader) -> Vec<(PathBuf, Reader)> {
        match reader.writer {
            Writer::Claude if path.file_stem().is_some_and(|n| n == reader.own.as_str()) => {
                let news = self.news(path.with_extension("").join("subagents"));
                let its = news.into_iter().filter_map(|path| {
                    let writer = match path.file_name()?.to_str()? {
                        CALLS => Writer::ClaudeCalls,
                        name if name.ends_with(".jsonl") => Writer::Claude,
                        _ => return None,
                    };
                    Some((path, Reader::new(writer, &reader.own)))
                });
                its.collect()
            }
            Writer::Codex => {
                let its = reader
                    .codex_sessions(path)
                    .and_then(|sessions| self.rollouts.get_mut(sessions))
                    .and_then(|login| login.remove(&reader.own))
                    .unwrap_or_default();
                let its = its.into_iter();
                its.map(|(path, own)| (path, Reader::new(Writer::Codex, &own)))
                    .collect()
            }
            _ => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct Head<'a> {
    #[serde(borrow)]
    payload: Meta<'a>,
}

#[derive(Deserialize)]
struct Meta<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    parent_thread_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    forked_from_id: Option<Cow<'a, str>>,
    thread_source: Option<serde_json::Value>,
}

pub(super) fn first_line(file: impl Read) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut file = BufReader::with_capacity(1 << 16, file.take(HEAD));
    file.read_until(b'\n', &mut line)?;
    Ok(line)
}

/// The conversation that a rollout is for, and its own ID. They are the same unless it is a
/// helper, or a side chat, which only says where it was opened.
fn head(path: &Path) -> Option<(String, String)> {
    let line = first_line(open_record(path).ok()?).ok()?;
    let Head { payload: meta } = serde_json::from_slice(&line).ok()?;
    let side = meta
        .thread_source
        .is_some_and(|from| from == "tui_side_chat");
    let of = match (meta.parent_thread_id, side) {
        (Some(parent), _) => Some(meta.session_id.unwrap_or(parent)),
        (None, true) => meta.forked_from_id,
        (None, false) => None,
    };
    let own = String::from(meta.id);
    Some((of.map_or_else(|| own.clone(), String::from), own))
}
