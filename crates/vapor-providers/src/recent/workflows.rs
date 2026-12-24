// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How far the workflows are that Claude Code runs beside a conversation.
//!
//! Each run has a folder beside the conversation's record. Its journal gets a row when an agent
//! begins and another when it is done. The client counts the same in the row under its prompt,
//! where an agent that failed isn't done. A run that ended has a file of its own.

use super::doing;
use super::tail::rows_with;
use crate::claude::BackgroundTracker;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{fs, mem};
use vapor_os::private_file::open_regular;
use vapor_proto::home::Live;

/// What passes sooner than this never shows.
const STANDS: Duration = Duration::from_secs(1);
/// A client that dies leaves its run without an end, and then nothing in the folder changes any
/// more. In a run that goes on, an agent can wait for ten minutes for one command.
const SILENT: Duration = Duration::from_secs(15 * 60);
/// How long until a silent folder is looked at again.
const AGAIN: Duration = Duration::from_secs(10);
/// The most runs that one line names.
const MOST: usize = 4;
/// The most bytes of a journal that one look reads.
const LIMIT: u64 = 8 << 20;
/// What a row of the journal says about its agent stands in front of the agent's answer.
const HEAD: usize = 300;

/// What a conversation says about its runs.
#[derive(Default)]
pub(super) struct Told {
    work: BackgroundTracker,
    /// The name of each run, and the ID that the note about its end has.
    runs: HashMap<String, (String, String)>,
}

impl Told {
    pub(super) fn running(&self, id: &str) -> Option<bool> {
        if self.work.has_ended(id) {
            return Some(false);
        }
        self.work
            .running()
            .iter()
            .any(|work| work.id == id)
            .then_some(true)
    }

    /// Claude Code names a run when it begins, and again from time to time while it goes on.
    pub(super) fn row(&mut self, row: &Value) {
        self.work.observe(row);
        let (began, note) = (&row["toolUseResult"], &row["attachment"]);
        let named = &note["workflow"];
        for (run, name, id) in [
            (&began["runId"], &began["workflowName"], &began["taskId"]),
            (&named["runId"], &named["name"], &note["taskId"]),
        ] {
            if let (Some(run), Some(name), Some(id)) = (run.as_str(), name.as_str(), id.as_str()) {
                let told = (name.to_owned(), id.to_owned());
                self.runs.insert(run.to_owned(), told);
            }
        }
    }

    /// The name of a run, and whether the client said that it is over.
    fn about(&self, run: &str) -> Option<(&str, bool)> {
        let (name, id) = self.runs.get(run)?;
        Some((name, self.work.has_ended(id)))
    }
}

/// The runs of one conversation that have no end.
pub(super) struct Runs {
    /// The conversation's folder, which has the name of its record.
    home: PathBuf,
    /// When a run was last added.
    added: Option<SystemTime>,
    runs: Vec<Run>,
}

struct Run {
    id: String,
    folder: PathBuf,
    began: SystemTime,
    /// When something in the folder changed, and when to look for that again.
    changed: SystemTime,
    again: SystemTime,
    /// Everything in the journal before this byte was read.
    at: u64,
    agents: HashSet<String>,
    done: HashSet<String>,
    /// Whether the conversation was searched for its name.
    searched: bool,
}

impl Runs {
    pub(super) fn new(record: &Path) -> Self {
        Self {
            home: record.with_extension(""),
            added: None,
            runs: Vec::new(),
        }
    }

    /// The runs that go on, the oldest first.
    pub(super) fn steps(&mut self, record: &Path, told: &mut Told, now: SystemTime) -> Vec<Live> {
        // Most conversations have none.
        if self.look(now).is_err() {
            self.runs.clear();
            return Vec::new();
        }
        let ends = self.home.join("workflows");
        self.runs
            .retain(|run| !ends.join(format!("{}.json", run.id)).exists());
        let steps = self.runs.iter_mut();
        let steps = steps.filter_map(|run| run.step(record, told, now));
        steps.take(MOST).collect()
    }

    /// Finds the runs that were added.
    fn look(&mut self, now: SystemTime) -> io::Result<()> {
        let folder = self.home.join("subagents/workflows");
        let added = folder.metadata()?.modified()?;
        if self.added == Some(added) {
            return Ok(());
        }
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            if let Ok(id) = entry.file_name().into_string()
                && self.runs.iter().all(|run| run.id != id)
            {
                self.runs.push(Run::new(id, &entry, now));
            }
        }
        self.runs.sort_by_key(|run| run.began);
        // The next one can come at the same moment, and then the time stays the same.
        self.added = (time_since(added, now) > STANDS).then_some(added);
        Ok(())
    }
}

impl Run {
    fn new(id: String, entry: &fs::DirEntry, now: SystemTime) -> Self {
        // Not every system knows when a folder was made.
        let times = entry.metadata().map(|to| [to.created(), to.modified()]);
        let began = times.into_iter().flatten().flatten().min();
        Self {
            id,
            folder: entry.path(),
            began: began.unwrap_or(now),
            changed: SystemTime::UNIX_EPOCH,
            again: SystemTime::UNIX_EPOCH,
            at: 0,
            agents: HashSet::new(),
            done: HashSet::new(),
            searched: false,
        }
    }

    fn step(&mut self, record: &Path, told: &mut Told, now: SystemTime) -> Option<Live> {
        if time_since(self.began, now) < STANDS || !self.goes_on(now) {
            return None;
        }
        self.count().ok()?;
        if told.about(&self.id).is_none() && !mem::replace(&mut self.searched, true) {
            // It can have begun long before anybody looked.
            let words = [&*self.id, "<task-notification>"];
            let _ = rows_with(record, &words, |row| told.row(row));
        }
        let (name, over) = told.about(&self.id).unwrap_or(("Workflow", false));
        (!over && !self.agents.is_empty()).then(|| Live::Steps {
            name: doing::name(name),
            done: self.done.len() as u32,
            of: self.agents.len() as u32,
        })
    }

    fn goes_on(&mut self, now: SystemTime) -> bool {
        let silent = |changed| time_since(changed, now) > SILENT;
        if silent(self.changed) && now >= self.again {
            self.again = now + AGAIN;
            let files = fs::read_dir(&self.folder).into_iter().flatten().flatten();
            let changed = files.filter_map(|file| file.metadata().ok()?.modified().ok());
            self.changed = changed.max().unwrap_or(self.changed);
        }
        !silent(self.changed)
    }

    /// Reads the rows that came since the last time.
    fn count(&mut self) -> io::Result<()> {
        let path = self.folder.join("journal.jsonl");
        let len = path.symlink_metadata()?.len();
        if len == self.at {
            return Ok(());
        }
        if len < self.at {
            // Somebody wrote it anew.
            self.at = 0;
            self.agents.clear();
            self.done.clear();
        }
        let mut file = open_regular(&path)?;
        file.seek(SeekFrom::Start(self.at))?;
        let mut rows = Vec::new();
        file.take(LIMIT).read_to_end(&mut rows)?;
        // The client can still be at the last one.
        let end = rows.iter().rposition(|byte| *byte == b'\n');
        let end = end.map_or(0, |at| at + 1);
        self.at += end as u64;
        for row in rows[..end].split(|byte| *byte == b'\n') {
            let head = String::from_utf8_lossy(&row[..row.len().min(HEAD)]);
            match agent(&head) {
                Some(("started", id)) => self.agents.insert(id.to_owned()),
                Some(("result", id)) => self.done.insert(id.to_owned()),
                _ => false,
            };
        }
        Ok(())
    }
}

fn time_since(then: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or_default()
}

/// What a row says, and about which agent: `{"type":"started","key":"…","agentId":"…",…`.
fn agent(row: &str) -> Option<(&str, &str)> {
    let (says, rest) = row.strip_prefix(r#"{"type":""#)?.split_once('"')?;
    let (_, rest) = rest.split_once(r#""agentId":""#)?;
    Some((says, rest.split_once('"')?.0))
}

#[cfg(test)]
#[path = "workflows_tests.rs"]
mod tests;
