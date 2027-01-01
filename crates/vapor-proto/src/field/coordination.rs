// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] The server supplies the writer and the project. A worker
//! label gives teammates a name to look for. It never changes who can act.

use super::{Draft, Entry, Kind, fields, valid_id, valid_topic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_FILES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reserve {
    pub files: Vec<String>,
    pub topic: String,
    pub text: String,
    pub source: Option<String>,
    pub worker: Option<String>,
    pub key: Option<String>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reservation {
    pub id: u64,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub targets: Vec<Reservation>,
    pub key: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    Reserved,
    AlreadyYours,
    WrongWriter,
    Stale,
    Ended,
    Missing,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Conflict {
    pub kind: ConflictKind,
    pub id: u64,
    pub entry: Option<Entry>,
}

/// [field.project] The first request describes the scope. Repeat it with next
/// until a complete view yields a cursor to use with after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Status {
    pub files: Vec<String>,
    pub notes: u32,
    pub kind: Option<Kind>,
    pub after: Option<String>,
    pub next: Option<String>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            notes: 5,
            kind: None,
            after: None,
            next: None,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StatusPage {
    pub at: u64,
    pub next: Option<String>,
    pub cursor: Option<String>,
    pub next_expiry: Option<u64>,
    pub more_notes: bool,
    pub removed: Vec<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Match {
    pub id: u64,
    pub reason: MatchReason,
    pub matched_words: u32,
}

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MatchReason {
    Exact,
    Title,
    Words,
    RelatedNote,
}

fn check_files(files: &[String]) -> Result<(), &'static str> {
    if files.len() > MAX_FILES || files.iter().collect::<BTreeSet<_>>().len() != files.len() {
        return Err("Name up to 32 different files.");
    }
    for file in files {
        fields(None, Some(file), None)?;
    }
    Ok(())
}

fn check_key(key: Option<&str>) -> Result<(), &'static str> {
    if key.is_some_and(|s| !valid_topic(s)) {
        return Err("Use the same format as a Field topic for the key or worker name.");
    }
    Ok(())
}

impl Reserve {
    pub fn draft(&self, file: &str) -> Draft {
        Draft {
            kind: Kind::Work,
            file: Some(file.into()),
            topic: self.topic.clone(),
            text: self.text.clone(),
            source: self.source.clone(),
            replaces: None,
        }
    }
    pub fn check(&self) -> Result<(), &'static str> {
        check_files(&self.files)?;
        check_key(self.key.as_deref())?;
        check_key(self.worker.as_deref())?;
        let first = self
            .files
            .first()
            .ok_or("Name the file you plan to edit with --file.")?;
        self.draft(first).check()
    }
}

impl Change {
    pub fn check(&self) -> Result<(), &'static str> {
        check_key(self.key.as_deref())?;
        if self.targets.is_empty()
            || self.targets.len() > MAX_FILES
            || self
                .targets
                .iter()
                .map(|r| r.id)
                .collect::<BTreeSet<_>>()
                .len()
                != self.targets.len()
            || self
                .targets
                .iter()
                .any(|r| !valid_id(r.id) || !valid_id(r.revision))
        {
            return Err("Give 1 to 32 different reservation numbers with their revisions.");
        }
        Ok(())
    }
}

impl Status {
    pub fn check(&self) -> Result<(), &'static str> {
        check_files(&self.files)?;
        if self.notes > 25 {
            return Err("Use --notes with a number from 0 to 25.");
        }
        if self.after.is_some() && self.next.is_some() {
            return Err("Choose --next for another page or --after for changes.");
        }
        for token in self.after.iter().chain(&self.next) {
            if token.is_empty()
                || token.len() > 512
                || !token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
            {
                return Err("Use a cursor from Field status or start again without a cursor.");
            }
        }
        Ok(())
    }
}

// [field.project] An old request can pass to a new
// daemon unchanged. Keep the one-file request readable by an older daemon.
#[test]
fn old_wire_requests_have_no_extra_fields_and_new_requests_are_bounded() {
    use super::{Action, Request};
    let old = r#"{"folder":"/app","action":{"done":7}}"#;
    let request: Request = serde_json::from_str(old).unwrap();
    assert!(!request.skip_stats);
    assert_eq!(serde_json::to_string(&request).unwrap(), old);
    let mut batch = Reserve {
        files: (0..MAX_FILES).map(|i| format!("dir/{i}")).collect(),
        topic: "worker".into(),
        text: "test".into(),
        worker: None,
        key: Some("one".into()),
        source: None,
    };
    batch.check().unwrap();
    batch.files.push("extra".into());
    assert!(batch.check().is_err());
    for bad in ["dir/0", "/root", ".git/refs", "../x", ""] {
        batch.files = vec!["dir/0".into(), bad.into()];
        assert!(batch.check().is_err());
    }
    assert!(
        Action::Finish(Change {
            targets: vec![
                Reservation { id: 1, revision: 1 },
                Reservation { id: 1, revision: 2 }
            ],
            key: None,
        })
        .check()
        .is_err()
    );
    assert!(
        Action::Renew(Change {
            targets: vec![Reservation { id: 1, revision: 0 }],
            key: None,
        })
        .check()
        .is_err()
    );
    for token in ["", "a b", "\n", &"x".repeat(513)] {
        assert!(
            Status {
                after: Some(token.into()),
                ..Default::default()
            }
            .check()
            .is_err()
        );
    }
    for days in [0, 31, u32::MAX] {
        assert!(
            Action::Stats {
                days,
                storage: false
            }
            .check()
            .is_err()
        );
    }
}
