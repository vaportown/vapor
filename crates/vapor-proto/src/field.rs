// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor Field connects a project's decisions and work to the chapters that explain them.

use crate::home::Chapter;
use serde::{Deserialize, Serialize};

mod coordination;
pub use coordination::*;
pub mod stats;

pub const ROUTE: &str = "/v1/field";
pub const PAGE: usize = 25;
pub const TEXT_BYTES: usize = 2048;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A session uses its registered folder. On writes, this folder must
    /// resolve to the same project, including across linked worktrees.
    pub folder: String,
    pub action: Action,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_stats: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Read(Query),
    Write(Draft),
    Done(u64),
    Reserve(Reserve),
    Renew(Change),
    Finish(Change),
    Status(Status),
    Stats {
        days: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        storage: bool,
    },
}

impl Action {
    pub fn is_read(&self) -> bool {
        matches!(self, Self::Read(_) | Self::Status(_) | Self::Stats { .. })
    }

    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Write(draft) => draft.source.as_deref(),
            Self::Reserve(batch) => batch.source.as_deref(),
            _ => None,
        }
    }

    pub fn check(&self) -> Result<(), &'static str> {
        match self {
            Self::Read(q) => q.check(),
            Self::Write(draft) => draft.check(),
            Self::Done(id) if !valid_id(*id) => {
                Err("Give the number of the reservation to release.")
            }
            Self::Reserve(batch) => batch.check(),
            Self::Finish(change) | Self::Renew(change) => change.check(),
            Self::Status(status) => status.check(),
            Self::Stats { days, .. } if !(1..=stats::MAX_DAYS).contains(days) => {
                Err("Use --days with a number from 1 to 30.")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Decision,
    Note,
    Work,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Note => "note",
            Self::Work => "work",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub kind: Kind,
    pub topic: String,
    pub text: String,
    pub file: Option<String>,
    pub source: Option<String>,
    pub replaces: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Query {
    pub words: String,
    /// Rank current decisions by the question in words, without citations from chapters.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub suggest: bool,
    /// Also match alternate wording in notes on a current decision's topic.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub related: bool,
    pub kind: Option<Kind>,
    pub topic: Option<String>,
    pub file: Option<String>,
    pub source: Option<String>,
    pub session: Option<String>,
    pub since: u64,
    pub until: Option<u64>,
    pub history: bool,
    pub chapters: bool,
    pub page: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub at: u64,
    /// None for a terminal outside an agent session. A standalone writer
    /// has a self-chosen `local:NAME` label, never a session identity.
    pub session: Option<String>,
    pub expires: Option<u64>,
    pub ended: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    #[serde(flatten)]
    pub draft: Draft,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Citation {
    /// The summary names the path, but no matching record cites this chapter.
    pub file_mention: bool,
    pub source: String,
    #[serde(flatten)]
    pub chapter: Chapter,
}

/// A local label for comparing boards. It never selects a project or grants access.
#[derive(Debug, Serialize, Deserialize)]
pub struct BoardProject {
    pub id: String,
    pub source: ProjectSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSource {
    SessionStart,
    CurrentFolder,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Board {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<BoardProject>,
    pub entries: Vec<Entry>,
    pub chapters: Vec<Citation>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub searched_chapters: bool,
    pub more: bool,
    /// On status pages these counts describe only the decisions returned
    /// on this page. Changes to requests alone do not advance the cursor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_impact: Vec<RequestImpact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<Conflict>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replayed: bool,
    /// Keep the original note reply byte for byte. Only the local counters
    /// need to distinguish a retry from an insert.
    #[serde(skip)]
    pub reused_note: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<stats::Stats>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<Match>,
}

/// Counts only. A board reader may have no access to the requests.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestImpact {
    pub topic: String,
    /// Distinct open requests citing this topic or requiring its check.
    pub requests: u64,
    /// Subsets can overlap when a request both cites and checks the topic.
    pub stale: u64,
    pub checks: u64,
}

fn line(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value == value.trim()
        && !value.chars().any(char::is_control)
}

pub fn valid_topic(topic: &str) -> bool {
    line(topic, 80)
        && topic.starts_with(|c: char| c.is_ascii_alphanumeric())
        && topic
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn fields(
    topic: Option<&str>,
    file: Option<&str>,
    source: Option<&str>,
) -> Result<(), &'static str> {
    if topic.is_some_and(|t| !valid_topic(t)) {
        return Err(
            "Start a topic with a letter or digit. Use up to 80 lowercase letters, digits, dots, underscores, or hyphens.",
        );
    }
    if let Some(file) = file
        && (!line(file, 512)
            || file.contains(['\\', ':'])
            || file.starts_with(['~', '-'])
            || file
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | ".git")))
    {
        return Err("Use a path from the project root, such as src/parser.rs.");
    }
    if let Some(source) = source
        && !chapter_id(source)
        && !web_link(source)
    {
        return Err("Use a chapter ID or an HTTPS link without credentials or a query string.");
    }
    Ok(())
}

pub fn chapter_id(value: &str) -> bool {
    value.strip_prefix("ch-").is_some_and(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A reference to display and look up literally. Vapor never opens it.
fn web_link(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '#']).next().unwrap_or_default();
    line(value, 1024)
        && !value.contains(['?', '\\', '@'])
        && !value.contains(char::is_whitespace)
        && host.contains('.')
        && host.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub fn valid_id(n: u64) -> bool {
    n != 0 && n <= i64::MAX as u64
}

impl Draft {
    pub fn check(&self) -> Result<(), &'static str> {
        fields(
            Some(&self.topic),
            self.file.as_deref(),
            self.source.as_deref(),
        )?;
        if !line(&self.text, TEXT_BYTES) {
            return Err("Write one line of up to 2,048 bytes.");
        }
        if self
            .replaces
            .is_some_and(|id| !valid_id(id) || self.kind != Kind::Decision)
        {
            return Err("Only a decision can replace a decision. Give its number with --replaces.");
        }
        if self.kind == Kind::Work && self.file.is_none() {
            return Err("Name the file you plan to edit with --file.");
        }
        Ok(())
    }
}

/// A question is always about current decisions. Only a search can request
/// history, chapters, or another page. Query remains the serialized form.
#[derive(Debug)]
pub enum Read<'a> {
    Ask {
        question: &'a str,
        file: Option<&'a str>,
        related: bool,
    },
    Find(&'a Query),
}

impl Query {
    pub fn find(words: String, file: Option<String>) -> Self {
        Self {
            words,
            file,
            ..Self::default()
        }
    }

    pub fn ask(words: String, file: Option<String>) -> Result<Self, &'static str> {
        let query = Self {
            suggest: true,
            kind: Some(Kind::Decision),
            words,
            file,
            ..Self::default()
        };
        query.read()?;
        Ok(query)
    }

    pub fn check(&self) -> Result<(), &'static str> {
        self.read().map(|_| ())
    }

    pub fn read(&self) -> Result<Read<'_>, &'static str> {
        fields(
            self.topic.as_deref(),
            self.file.as_deref(),
            self.source.as_deref(),
        )?;
        if (!self.words.is_empty() && !line(&self.words, 512))
            || self.session.as_deref().is_some_and(|s| !line(s, 256))
        {
            return Err("Use up to 512 bytes of search text and a session ID of up to 256 bytes.");
        }
        if self.related && !self.suggest {
            return Err("Use --related with ask.");
        }
        if self.suggest
            && (self.words.is_empty()
                || self.history
                || self.chapters
                || self.page != 0
                || self.kind != Some(Kind::Decision)
                || self.since != 0
                || self.until.is_some()
                || self.session.is_some()
                || self.topic.is_some()
                || self.source.is_some())
        {
            return Err("Give a question and, optionally, a project file.");
        }
        if self.since > i64::MAX as u64
            || self.until.is_some_and(|n| n <= self.since || !valid_id(n))
        {
            return Err("Use a start time before the end time.");
        }
        if self.suggest {
            Ok(Read::Ask {
                question: &self.words,
                file: self.file.as_deref(),
                related: self.related,
            })
        } else {
            Ok(Read::Find(self))
        }
    }
}

// [field.project] A question cannot select withdrawn decisions or attach chapters.
#[test]
fn questions_use_the_same_wire_fields_but_cannot_select_history() {
    let mut q = Query::ask("Which retry?".into(), Some("lib.rs".into())).unwrap();
    assert!(matches!(
        q.read(),
        Ok(Read::Ask {
            question: "Which retry?",
            file: Some("lib.rs"),
            related: false,
        })
    ));
    assert_eq!(q.kind, Some(Kind::Decision));
    q.history = true;
    assert!(q.read().is_err());
    q.suggest = false;
    assert!(matches!(q.read(), Ok(Read::Find(_))));
    q.suggest = true;
    q.history = false;
    q.chapters = true;
    assert!(q.read().is_err());
}
