// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Page a current inventory or the changes since the last
//! complete inventory. Neither a read nor an abandoned page needs a write.

use super::{
    Board, Kind, PAGE, SELECT, SqliteConn, VaporStore, entry, project_time, request_impact,
};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use vapor_proto::field::{Status, StatusPage};

#[cfg(test)]
mod tests;

const INVALID: &str =
    "This cursor does not match Field status. Start again without --after or --next.";
const CHANGED: &str = "A record changed or expired between pages. Discard these pages and retry without --next. If you started with --after, use the same cursor.";

// Sort newest first within a group. Resume at the first key we did not send.
type Key = (u64, Reverse<u64>);
const WORK: u64 = 0;
const DECISION: u64 = 1;
const NOTE: u64 = 2;
const REMOVED: u64 = 3;
const MAX: u64 = i64::MAX as u64;

#[derive(Clone, Copy, Default)]
struct Mark {
    last: u64,
    edit: u64,
    at: u64,
}

struct View<'a> {
    conn: &'a SqliteConn,
    project: &'a str,
    request: &'a Status,
    files: String,
    from: Mark,
    to: Mark,
    start: Key,
    keys: Vec<Key>,
}

pub(super) fn status(
    db: &VaporStore,
    project: &str,
    request: &Status,
    now: u64,
) -> Result<Board, String> {
    request.check()?;
    if now > MAX {
        return Err("Check the system clock and try Field status again.".into());
    }
    let mut files: Vec<_> = request.files.iter().collect();
    files.sort_unstable();
    let files = serde_json::to_string(&files).map_err(|e| e.to_string())?;
    db.read(|conn| {
        conn.with_snapshot(|conn| {
            let at = project_time(conn, project, now)?;
            let head = conn.query_cached(
                "SELECT (SELECT max(id) FROM field_entries INDEXED BY field_recent WHERE project=?1),
                        (SELECT max(seq) FROM field_edits WHERE project=?1)",
                &[project.into()],
            )?;
            View {
                conn,
                project,
                request,
                files,
                from: Mark::default(),
                to: Mark {
                    last: head[0].get_u64(0),
                    edit: head[0].get_u64(1),
                    at,
                },
                start: (WORK, Reverse(MAX)),
                keys: Vec::new(),
            }
            .page()
        })
    })
}

impl View<'_> {
    // Bind the cursor to the latest insert and edit in this database, even
    // when two restores have the same row and sequence numbers. An empty
    // board has no event yet. Its delta is a complete inventory.
    // The checksum detects a mistyped cursor. The caller supplies the project.
    fn token(&self, numbers: &[u64]) -> Result<String, String> {
        let event = if numbers[0] == 0 {
            String::new()
        } else {
            self.conn
                .query_cached(
                    "SELECT event FROM field_changes c JOIN field_entries e ON e.id=c.entry
                     WHERE c.entry=?1 AND c.op='write' AND e.project=?2",
                    &[numbers[0].into(), self.project.into()],
                )?
                .first()
                .ok_or(INVALID)?
                .get_string(0)
        };
        let edit = if numbers[1] == 0 {
            String::new()
        } else {
            self.conn
                .query_cached(
                    "SELECT hex(event) FROM field_edit_ids WHERE seq=?1",
                    &[numbers[1].into()],
                )?
                .first()
                .ok_or(INVALID)?
                .get_string(0)
        };
        let scope = serde_json::to_vec(&(
            "field.status.1",
            self.project,
            self.request.kind,
            self.request.notes,
            &self.files,
            event,
            edit,
            numbers,
        ))
        .map_err(|e| e.to_string())?;
        let digest = Sha256::digest(scope);
        let data = numbers
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".");
        Ok(format!("{data}.{}", crate::hex_encode(&digest[..16])))
    }

    fn parse<const N: usize>(&self, text: &str) -> Result<[u64; N], String> {
        let mut parts = text.split('.');
        let mut values = [0; N];
        for value in &mut values {
            *value = parts
                .next()
                .and_then(|s| s.parse().ok())
                .filter(|v| *v <= MAX)
                .ok_or(INVALID)?;
        }
        if self.token(&values)? != text {
            return Err(INVALID.into());
        }
        Ok(values)
    }

    // A page includes only entries present at its first read. An edit to one
    // of them may invalidate an earlier page. Check only the changed entries,
    // including the original path when a decision moved to another file.
    fn edited_since(&self, last: u64, edit: u64) -> Result<bool, String> {
        if self.to.edit == edit {
            return Ok(false);
        }
        let changed = self.conn.query_cached(
            "SELECT 1 FROM field_edits a CROSS JOIN field_entries e ON e.id=a.entry
             WHERE a.project=?1 AND a.seq>?2 AND a.entry<=?3 AND e.project=?1
             AND (?4 IS NULL OR e.kind=?4)
             AND (?5 IS NULL OR e.file IN (SELECT value FROM json_each(?5))) LIMIT 1",
            &[
                self.project.into(),
                edit.into(),
                last.into(),
                self.request.kind.map(|k| k.name().to_owned()).into(),
                (!self.request.files.is_empty())
                    .then(|| self.files.clone())
                    .into(),
            ],
        )?;
        Ok(!changed.is_empty())
    }

    fn resume(&mut self) -> Result<Option<u64>, String> {
        let expiry = if let Some(next) = &self.request.next {
            let [last, edit, at, deadline, row, seq, since, group, id] = self.parse(next)?;
            if last > self.to.last
                || edit > self.to.edit
                || at > self.to.at
                || (deadline != 0 && deadline <= self.to.at)
                || self.edited_since(last, edit)?
            {
                return Err(CHANGED.into());
            }
            // Keep appends for --after, even when they match this scope.
            // The final cursor must describe the first page's snapshot.
            self.to = Mark { last, edit, at };
            self.start = (group, Reverse(id));
            self.from = Mark {
                last: row,
                edit: seq,
                at: since,
            };
            (deadline != 0).then_some(deadline)
        } else {
            if let Some(after) = &self.request.after {
                let [last, edit, at] = self.parse(after)?;
                self.from = Mark { last, edit, at };
            }
            self.expiry()?
        };
        if self.from.last > self.to.last
            || self.from.edit > self.to.edit
            || self.from.at > self.to.at
        {
            return Err(INVALID.into());
        }
        Ok(expiry)
    }

    fn wants(&self, kind: Kind) -> bool {
        self.request.kind.is_none_or(|k| k == kind)
    }

    fn work_index(&self) -> &'static str {
        if self.request.files.is_empty() {
            "field_active"
        } else {
            "field_available_conflict"
        }
    }

    fn expiry(&self) -> Result<Option<u64>, String> {
        if !self.wants(Kind::Work) {
            return Ok(None);
        }
        let rows = if self.request.files.is_empty() {
            self.conn.query_cached(
                "SELECT min(expires) FROM field_entries INDEXED BY field_active
                 WHERE project=?1 AND kind='work' AND ended IS NULL AND expires>?2",
                &[self.project.into(), self.to.at.into()],
            )?
        } else {
            self.conn.query_cached(
                "SELECT min(expires) FROM field_entries INDEXED BY field_available_conflict
                 WHERE project=?1 AND kind='work' AND ended IS NULL AND expires>?2
                 AND file IN (SELECT value FROM json_each(?3))",
                &[
                    self.project.into(),
                    self.to.at.into(),
                    self.files.as_str().into(),
                ],
            )?
        };
        Ok(rows[0].get_opt_i64(0).map(|x| x as u64))
    }

    // Bound every candidate list before fetching bodies. The source and
    // predicates are fixed below. File names and cursor values are bound.
    fn collect(&mut self, group: u64, source: &str, predicate: &str) -> Result<(), String> {
        if group < self.start.0 {
            return Ok(());
        }
        let through = if group == self.start.0 {
            self.start.1.0.min(self.to.last)
        } else {
            self.to.last
        };
        let files = if self.request.files.is_empty() {
            ""
        } else {
            "AND e.file IN (SELECT value FROM json_each(?6))"
        };
        let sql = format!(
            "SELECT e.id FROM {source} WHERE e.project=?1 AND {predicate}
             {files} AND e.id<=?7 ORDER BY e.id DESC LIMIT {}",
            PAGE + 1
        );
        let rows = self.conn.query_cached(
            &sql,
            &[
                self.project.into(),
                self.from.last.into(),
                self.from.edit.into(),
                self.from.at.into(),
                self.to.at.into(),
                self.files.as_str().into(),
                through.into(),
            ],
        )?;
        self.keys
            .extend(rows.iter().map(|r| (group, Reverse(r.get_u64(0)))));
        Ok(())
    }

    fn inventory(&mut self) -> Result<(), String> {
        let work = format!("field_entries e INDEXED BY {}", self.work_index());
        // A scoped reader can skip changes to every other path, even
        // after a long absence. A global poll can seek to the last id.
        let global_delta = self.request.files.is_empty() && self.from.last != 0;
        let recent = "field_entries e INDEXED BY field_recent";
        // Start with the small range of edits before looking up their entries.
        let edits = "field_edits a CROSS JOIN field_entries e ON e.id=a.entry";
        if self.wants(Kind::Work) {
            if self.to.last > self.from.last {
                self.collect(
                    WORK,
                    if global_delta { recent } else { &work },
                    "e.kind='work' AND e.ended IS NULL AND e.expires>?5 AND e.id>?2",
                )?;
            }
            if self.from.last > 0 && self.to.edit > self.from.edit {
                self.collect(
                    WORK,
                    edits,
                    "a.project=?1 AND a.seq>?3 AND e.id<=?2 AND e.kind='work'
                     AND e.ended IS NULL AND e.expires>?5",
                )?;
                self.collect(
                    REMOVED,
                    edits,
                    "a.project=?1 AND a.seq>?3 AND e.id<=?2 AND e.kind='work'
                     AND e.ended IS NOT NULL AND e.expires>?4",
                )?;
            }
            if self.from.last > 0 && self.to.at > self.from.at {
                self.collect(
                    REMOVED,
                    &work,
                    "e.kind='work' AND e.ended IS NULL AND e.id<=?2
                     AND e.expires>?4 AND e.expires<=?5",
                )?;
            }
        }
        if self.wants(Kind::Decision) && self.to.last > self.from.last {
            let choices = if global_delta {
                recent
            } else if self.request.files.is_empty() {
                "field_entries e INDEXED BY field_decision"
            } else {
                "field_entries e INDEXED BY field_current_file"
            };
            self.collect(
                DECISION,
                choices,
                "e.kind='decision' AND e.ended IS NULL AND e.id>?2",
            )?;
            if self.from.last > 0 && self.to.edit > self.from.edit {
                // Test the old path. A replacement may have moved to another file.
                self.collect(
                    REMOVED,
                    edits,
                    "a.project=?1 AND a.seq>?3 AND e.id<=?2
                     AND e.kind='decision' AND e.ended IS NOT NULL",
                )?;
            }
        }
        Ok(())
    }

    fn preview(&self, file: Option<&str>, last: u64) -> Result<Vec<u64>, String> {
        let limit = u64::from(self.request.notes) + 1;
        let rows = if let Some(file) = file {
            self.conn.query_cached(
                "SELECT id FROM field_entries INDEXED BY field_notes_file
                 WHERE project=?1 AND file=?2 AND kind='note' AND id<=?3
                 ORDER BY id DESC LIMIT ?4",
                &[self.project.into(), file.into(), last.into(), limit.into()],
            )?
        } else {
            self.conn.query_cached(
                "SELECT id FROM field_entries INDEXED BY field_board_order
                 WHERE project=?1 AND (kind='work')=0 AND kind='note' AND id<=?2
                 ORDER BY id DESC LIMIT ?3",
                &[self.project.into(), last.into(), limit.into()],
            )?
        };
        Ok(rows.iter().map(|r| r.get_u64(0)).collect())
    }

    fn notes(&mut self) -> Result<bool, String> {
        if !self.wants(Kind::Note) {
            return Ok(false);
        }
        let limit = self.request.notes as usize;
        let mut omitted = false;
        for index in 0..self.request.files.len().max(1) {
            let file = self.request.files.get(index).map(String::as_str);
            let newest = self.preview(file, self.to.last)?;
            omitted |= newest.len() > limit;
            let added = newest
                .iter()
                .take(limit)
                .take_while(|id| **id > self.from.last);
            self.keys.extend(added.map(|&id| (NOTE, Reverse(id))));
            // Notes only append. A new note can push the oldest preview
            // item off the board without changing the saved record.
            if self.from.last != 0
                && newest.len() > limit
                && limit > 0
                && newest[0] > self.from.last
            {
                let old = self.preview(file, self.from.last)?;
                self.keys.extend(
                    old.into_iter()
                        .take(limit)
                        .filter(|&id| id < newest[limit - 1])
                        .map(|id| (REMOVED, Reverse(id))),
                );
            }
        }
        Ok(omitted)
    }

    fn page(mut self) -> Result<Board, String> {
        let next_expiry = self.resume()?;
        self.inventory()?;
        let mut page = StatusPage {
            at: self.to.at,
            next_expiry,
            more_notes: self.notes()?,
            ..StatusPage::default()
        };
        self.keys.retain(|key| *key >= self.start);
        self.keys.sort_unstable();
        let Mark { last, edit, at } = self.to;
        if let Some(&(group, Reverse(id))) = self.keys.get(PAGE) {
            page.next = Some(self.token(&[
                last,
                edit,
                at,
                page.next_expiry.unwrap_or(0),
                self.from.last,
                self.from.edit,
                self.from.at,
                group,
                id,
            ])?);
        } else {
            page.cursor = Some(self.token(&[last, edit, at])?);
        }
        let mut ids = Vec::new();
        for (group, Reverse(id)) in self.keys.into_iter().take(PAGE) {
            if group == REMOVED {
                page.removed.push(id);
            } else {
                ids.push(id);
            }
        }
        let mut board = Board {
            more: page.next.is_some(),
            status: Some(page),
            ..Board::default()
        };
        if !ids.is_empty() {
            let ids = serde_json::to_string(&ids).map_err(|e| e.to_string())?;
            let rows = self.conn.query_cached(
                &format!("{SELECT} NOT INDEXED WHERE project=?1 AND id IN (SELECT value FROM json_each(?2))
                          ORDER BY (kind='work') DESC,kind,id DESC"),
                &[self.project.into(), ids.into()],
            )?;
            board.entries = rows
                .iter()
                .map(|row| entry(row, at))
                .collect::<Result<_, _>>()?;
            super::reservations::populate(self.conn, &mut board.entries, at)?;
            let topics: Vec<_> = board
                .entries
                .iter()
                .filter(|e| e.draft.kind == Kind::Decision)
                .map(|e| e.draft.topic.as_str())
                .collect();
            board.request_impact = request_impact(self.conn, self.project, &topics)?;
        }
        Ok(board)
    }
}
