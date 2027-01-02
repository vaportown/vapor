// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.live] Keep one large chart's token sums for a quick return.
//! A closed reader leaves no cursor, answer IDs, event marks, or text here.

use super::*;
use vapor_os::private_file::{file_change_time, file_identity, open_regular};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) len: u64,
    modified: Option<SystemTime>,
    identity: Option<(u64, u64)>,
    changed: Option<(i64, i64)>,
}

impl Stamp {
    pub(super) fn grew_to(self, next: Self) -> bool {
        self.identity == next.identity && next.len > self.len
    }

    pub(super) fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            identity: file_identity(meta),
            changed: file_change_time(meta),
        }
    }
}

struct Source {
    stamp: Stamp,
    owner: Owner,
    writer: Writer,
    own: String,
}

pub(in crate::home::used) struct Saved {
    id: String,
    began: Secs,
    through: Secs,
    at: Secs,
    latest: Secs,
    files: HashMap<PathBuf, Source>,
    totals: Totals,
}

impl Saved {
    pub(super) fn recent(&self, now: Secs) -> bool {
        now.checked_sub(self.at).is_some_and(|age| age < 60)
    }

    pub(super) fn save(
        task: &TaskRecord,
        through: Secs,
        at: Secs,
        reader: &Session,
        totals: Totals,
    ) -> Option<Self> {
        if totals.partial || reader.reread_on_open || reader.files.len() > 64 {
            return None;
        }
        let bytes = reader
            .files
            .values()
            .map(|c| c.stamp.len)
            .fold(0_u64, u64::saturating_add);
        if bytes < MOST {
            return None;
        }
        let mut files = HashMap::new();
        for (path, cursor) in &reader.files {
            let stamp = cursor.stamp;
            stamp.identity?;
            stamp.changed?;
            stamp.modified?;
            files.insert(
                path.clone(),
                Source {
                    stamp,
                    owner: cursor.owner.clone(),
                    writer: cursor.reader.writer,
                    own: cursor.reader.own.clone(),
                },
            );
        }
        Some(Self {
            id: task.id.clone(),
            began: task.created_at_secs,
            through,
            at,
            latest: reader.answers.values().map(|a| a.at).max()?,
            files,
            totals,
        })
    }

    pub(super) fn get<'a>(
        &self,
        task: &TaskRecord,
        through: Secs,
        idle: Option<Secs>,
        files: impl Iterator<Item = &'a Followed>,
    ) -> Option<&Totals> {
        let end = idle.map_or(through, |last| last.max(self.latest));
        let sums = &self.totals;
        // For a rolling week the first bar starts at or after the scan
        // cutoff. Only a change of bar boundaries moves answers between bins.
        if self.id != task.id
            || self.began != task.created_at_secs
            || through < self.through
            || interval(self.began, end) != (sums.start, sums.step, sums.count)
        {
            return None;
        }
        // Discovery can add a helper without touching its parent's file.
        // Require the same complete list and recheck access to every source.
        let (found, incomplete) =
            inputs(task, files, |path| open_regular(path).ok()?.metadata().ok());
        if incomplete || found.len() != self.files.len() {
            return None;
        }
        for Input { file, owner, stamp } in found {
            let old = self.files.get(&file.path)?;
            if old.owner != *owner
                || old.own != file.reader.own
                || old.writer != file.reader.writer
                || old.stamp != stamp
            {
                return None;
            }
        }
        Some(sums)
    }
}
