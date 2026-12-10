// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local manifest and live references for finished whole files in vapor.db.
//! File bytes, the name key and filesystem paths never enter these tables.

use crate::{FileId, FileKind, Placement, Way};
use serde::{Deserialize, Serialize};
use std::io;
use vapor_os::rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

mod admission;
pub use admission::{AdmissionLimit, check_admission};

mod retention;
pub use retention::*;
#[cfg(test)]
mod tests;

const BLOCK_SIZE: u64 = 1 << 20;
const MAX_PAGE: usize = 200;

fn sql(e: vapor_os::rusqlite::Error) -> io::Error {
    use vapor_os::rusqlite::ErrorCode;
    if matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) {
        io::Error::new(io::ErrorKind::WouldBlock, e)
    } else {
        io::Error::other(e)
    }
}
fn unsigned(row: &vapor_os::rusqlite::Row<'_>, column: usize) -> vapor_os::rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value)
        .map_err(|_| vapor_os::rusqlite::Error::IntegralValueOutOfRange(column, value))
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}
fn absent() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "file not found")
}
fn conflict(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, msg)
}

fn label(value: &str) -> io::Result<()> {
    if value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
        Err(invalid(
            "expected a nonempty reference or label of at most 1024 bytes",
        ))
    } else {
        Ok(())
    }
}
fn enum_name(value: impl Serialize) -> io::Result<String> {
    serde_json::to_value(value)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("invalid file enum"))
}

pub fn initialize(db: &Connection) -> io::Result<()> {
    db.execute_batch(include_str!("manifest/schema.sql"))
        .map_err(sql)
}

#[derive(Serialize)]
pub struct NewFile<'a> {
    pub id: &'a FileId,
    pub kind: FileKind,
    pub way: Way,
    pub placement: Placement,
    pub mime: &'a str,
    pub bytes: u64,
    pub sha256: &'a str,
    pub blocks: &'a [String],
    pub name: &'a str,
    pub made_by: &'a str,
    pub origin: &'a str,
    pub made_at: i64,
    #[serde(skip)]
    pub holder: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub id: FileId,
    pub kind: FileKind,
    pub way: Way,
    pub placement: Placement,
    pub mime: String,
    pub bytes: u64,
    pub sha256: String,
    pub blocks: Vec<String>,
    pub block_size: u64,
    pub name: String,
    pub made_by: String,
    pub origin: String,
    pub made_at: i64,
    #[serde(default)]
    pub held: Vec<String>,
    #[serde(default)]
    pub pins: Vec<String>,
    #[serde(default)]
    pub trash: Option<TrashEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub cycle: i64,
    pub at: i64,
    pub actor: String,
    pub host: String,
    pub rule: Option<String>,
    pub noticed_at: Option<i64>,
}

pub struct ListQuery<'a> {
    pub trash: bool,
    pub kind: Option<FileKind>,
    pub held_by: Option<&'a str>,
    pub after: Option<&'a str>,
    pub limit: usize,
}

impl Default for ListQuery<'_> {
    fn default() -> Self {
        Self {
            trash: false,
            kind: None,
            held_by: None,
            after: None,
            limit: 50,
        }
    }
}

impl NewFile<'_> {
    fn validate(&self) -> io::Result<()> {
        crate::check_name(self.name)?;
        for value in [self.mime, self.made_by, self.origin] {
            label(value)?;
        }
        if let Some(holder) = self.holder {
            label(holder)?;
        }
        if self.made_at < 0
            || self.bytes > i64::MAX as u64
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("invalid file digest, size or creation time"));
        }
        if self.blocks.len() as u64 != self.bytes.div_ceil(BLOCK_SIZE).max(1)
            || !self.blocks.iter().all(|s| {
                s.strip_prefix("b_").is_some_and(|addr| {
                    addr.len() == 32 && addr.bytes().all(|b| crate::CROCKFORD.contains(&b))
                })
            })
        {
            return Err(invalid("invalid file block list"));
        }
        Ok(())
    }
}

/// One transaction binds the metadata and the holder. A verified re-ingest can
/// revive a tombstone. An ordinary reference alone cannot recreate purged bytes.
pub fn insert(db: &mut Connection, file: NewFile<'_>) -> io::Result<FileMeta> {
    insert_with(db, file, |_, _, _| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionChange {
    Added,
    Restored,
    Existing,
}

/// Register producer intent on this same connection. Any failure rolls back
/// the file, its references, the admission receipt and the intent together.
pub fn insert_with(
    db: &mut Connection,
    file: NewFile<'_>,
    register: impl FnOnce(&Connection, &FileMeta, AdmissionChange) -> io::Result<()>,
) -> io::Result<FileMeta> {
    file.validate()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    check_admission(
        &tx,
        file.id,
        file.bytes,
        file.made_by,
        file.origin,
        file.made_at,
    )?;
    let id = file.id.as_str();
    let previous = tx
        .query_row(
            "SELECT metadata, trash_cycle IS NOT NULL OR purged_at IS NOT NULL
             FROM file_manifest WHERE id=?1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()
        .map_err(sql)?;
    let change;
    if let Some((previous, was_trashed)) = previous {
        change = if was_trashed {
            AdmissionChange::Restored
        } else {
            AdmissionChange::Existing
        };
        let old: FileMeta = serde_json::from_str(&previous)?;
        if old.sha256 != file.sha256 || old.bytes != file.bytes || old.blocks != file.blocks {
            return Err(conflict(
                "a file with different content already has this id",
            ));
        }
        tx.execute(
            "UPDATE file_manifest SET purged_at=NULL WHERE id=?1 AND purged_at IS NOT NULL",
            [id],
        )
        .map_err(sql)?;
        retention::restore_cycle(&tx, file.id)?;
    } else {
        change = AdmissionChange::Added;
        let mut metadata = serde_json::to_value(&file)?;
        metadata["block_size"] = BLOCK_SIZE.into();
        if let Some(mime) = known_object(&tx, file.sha256)? {
            metadata["mime"] = serde_json::Value::String(mime);
        }
        tx.execute(
            "INSERT INTO file_manifest(id,kind,bytes,metadata) VALUES(?1,?2,?3,?4)",
            params![
                id,
                enum_name(file.kind)?,
                file.bytes as i64,
                serde_json::to_string(&metadata)?
            ],
        )
        .map_err(sql)?;
    }
    // All aliases in this local object store inherit the strictest placement ever
    // recorded for these bytes. Changing kind, MIME, way or name cannot widen it.
    let stored: String = tx.query_row(
        "SELECT json_extract(metadata,'$.placement') FROM file_manifest
         WHERE json_extract(metadata,'$.sha256')=?1 ORDER BY CASE json_extract(metadata,'$.placement')
             WHEN 'origin-only' THEN 2 WHEN 'on-open' THEN 1 ELSE 0 END DESC LIMIT 1",
        [file.sha256], |row| row.get(0),
    ).map_err(sql)?;
    let strictest = match (stored.as_str(), file.placement) {
        ("origin-only", _) | (_, Placement::OriginOnly) => "origin-only",
        ("on-open", _) | (_, Placement::OnOpen) => "on-open",
        ("all", Placement::All) => "all",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown stored placement",
            ));
        }
    };
    tx.execute(
        "UPDATE file_manifest SET metadata=json_set(metadata,'$.placement',?1)
         WHERE json_extract(metadata,'$.sha256')=?2 AND json_extract(metadata,'$.placement')<>?1",
        params![strictest, file.sha256],
    )
    .map_err(sql)?;
    if let Some(holder) = file.holder {
        attach_holder(&tx, id, holder)?;
    }
    admission::record(&tx, &file)?;
    let result = get(&tx, file.id)?.ok_or_else(absent)?;
    register(&tx, &result, change)?;
    tx.commit().map_err(sql)?;
    Ok(result)
}

/// A logical tombstone still names local bytes. Until physical collection exists,
/// scans must continue to recognize the original object and its MIME extension.
pub fn known_object(db: &Connection, sha256: &str) -> io::Result<Option<String>> {
    db.query_row(
        "SELECT json_extract(metadata,'$.mime') FROM file_manifest
         WHERE json_extract(metadata,'$.sha256')=?1 LIMIT 1",
        [sha256],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql)
}

/// All parts of one response come from one SQLite read snapshot.
pub fn get(db: &Connection, id: &FileId) -> io::Result<Option<FileMeta>> {
    let row = db.query_row("SELECT f.metadata,
        (SELECT json_group_array(holder) FROM (SELECT holder FROM file_holder WHERE file_id=f.id AND active=1 ORDER BY holder)),
        (SELECT json_group_array(host) FROM (SELECT host FROM file_pin WHERE file_id=f.id ORDER BY host)),
        t.cycle,t.at,t.actor,t.host,t.rule,t.noticed_at
        FROM file_manifest f LEFT JOIN file_trash t ON t.cycle=f.trash_cycle AND t.file_id=f.id
        WHERE f.id=?1 AND f.purged_at IS NULL",[id.as_str()], |row| {
        let trash = match row.get::<_, Option<i64>>(3)? {
            Some(cycle) => Some(TrashEntry {
                cycle,
                at: row.get(4)?,
                actor: row.get(5)?,
                host: row.get(6)?,
                rule: row.get(7)?,
                noticed_at: row.get(8)?,
            }),
            None => None,
        };
        Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,trash))
    }).optional().map_err(sql)?;
    row.map(|(metadata, holders, pins, trash)| {
        let mut m: FileMeta = serde_json::from_str(&metadata)?;
        m.held = serde_json::from_str(&holders)?;
        m.pins = serde_json::from_str(&pins)?;
        m.trash = trash;
        Ok(m)
    })
    .transpose()
}

pub fn list(db: &Connection, query: &ListQuery<'_>) -> io::Result<Vec<FileMeta>> {
    list_rows(db, query, Some(query.trash))
}

/// A single ordered page spanning live and trashed rows for local export.
pub fn list_including_trash(db: &Connection, query: &ListQuery<'_>) -> io::Result<Vec<FileMeta>> {
    list_rows(db, query, None)
}

fn list_rows(
    db: &Connection,
    query: &ListQuery<'_>,
    trash: Option<bool>,
) -> io::Result<Vec<FileMeta>> {
    if !(1..=MAX_PAGE).contains(&query.limit) {
        return Err(invalid("file page limit must be between 1 and 200"));
    }
    if let Some(holder) = query.held_by {
        label(holder)?;
    }
    let kind = query.kind.map(enum_name).transpose()?;
    let mut stmt = db.prepare("SELECT id FROM file_manifest f WHERE purged_at IS NULL AND
       (?1 IS NULL OR (trash_cycle IS NOT NULL)=?1) AND id>?2 AND (?3 IS NULL OR kind=?3) AND
       (?4 IS NULL OR EXISTS(SELECT 1 FROM file_holder h WHERE h.file_id=f.id AND h.holder=?4 AND h.active=1))
       ORDER BY id LIMIT ?5").map_err(sql)?;
    let rows = stmt
        .query_map(
            params![
                trash,
                query.after.unwrap_or(""),
                kind,
                query.held_by,
                query.limit as i64
            ],
            |r| r.get::<_, String>(0),
        )
        .map_err(sql)?;
    let mut result = Vec::new();
    for row in rows {
        let id = FileId::try_from(row.map_err(sql)?)?;
        result.push(get(db, &id)?.ok_or_else(absent)?);
    }
    Ok(result)
}

fn require_file(db: &Connection, id: &FileId) -> io::Result<()> {
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM file_manifest WHERE id=?1 AND purged_at IS NULL)",
            [id.as_str()],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if exists { Ok(()) } else { Err(absent()) }
}

fn attach_holder(db: &Connection, id: &str, holder: &str) -> io::Result<()> {
    db.execute(
        "INSERT INTO file_holder(file_id,holder) VALUES(?1,?2)
         ON CONFLICT(file_id,holder) DO UPDATE SET active=1",
        params![id, holder],
    )
    .map_err(sql)?;
    Ok(())
}

/// A live field version revives a trashed row in the same write transaction.
pub fn set_holder(db: &mut Connection, id: &FileId, holder: &str, held: bool) -> io::Result<()> {
    label(holder)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if held {
        retention::restore_cycle(&tx, id)?;
        attach_holder(&tx, id.as_str(), holder)?;
    } else {
        require_file(&tx, id)?;
        tx.execute(
            "DELETE FROM file_holder WHERE file_id=?1 AND holder=?2",
            params![id.as_str(), holder],
        )
        .map_err(sql)?;
    }
    tx.commit().map_err(sql)
}

pub fn set_pin(db: &mut Connection, id: &FileId, host: &str, pinned: bool) -> io::Result<()> {
    label(host)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if pinned {
        retention::restore_cycle(&tx, id)?;
        tx.execute(
            "INSERT OR IGNORE INTO file_pin(file_id,host) VALUES(?1,?2)",
            params![id.as_str(), host],
        )
        .map_err(sql)?;
    } else {
        require_file(&tx, id)?;
        tx.execute(
            "DELETE FROM file_pin WHERE file_id=?1 AND host=?2",
            params![id.as_str(), host],
        )
        .map_err(sql)?;
    }
    tx.commit().map_err(sql)
}
