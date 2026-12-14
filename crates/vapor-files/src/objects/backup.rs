// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local backup carries one directory binding, then exactly the bytes named by
//! the SQLite snapshot in binary file ID order. No paths come from the archive.

use super::{BLOCK, Facts, Objects, matches_digest};
use crate::{DEFAULT_MAX_BYTES, binding::Binding, manifest::FileMeta};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use vapor_os::object_dir::{is_read_only, read_only, same_file, try_own};
use vapor_os::rusqlite::Connection;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Inventory {
    pub files: u64,
    pub bytes: u64,
    pub trash: u64,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "check the file library, its original key, and each stored file",
    )
}

/// Hold the publication lock across both the database snapshot and the last
/// object read. Never audit, repair, or quarantine the source during backup.
pub struct Capture(Option<(Objects, File)>);

impl Capture {
    pub fn lock(dir: &Path) -> io::Result<Self> {
        let Some(objects) = Objects::open_existing(dir)? else {
            return match fs::symlink_metadata(dir.join("files")) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self(None)),
                _ => Err(invalid()),
            };
        };
        let lock = objects.files.read(".write-lock".as_ref())?;
        if !try_own(&lock)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the file library is busy, try again",
            ));
        }
        Ok(Self(Some((objects, lock))))
    }

    pub fn write(self, snapshot: &Connection, mut output: impl Write) -> io::Result<Inventory> {
        let (objects, _lock, key) = match (self.0, name_key(snapshot)?) {
            (None, None) => return Ok(Inventory::default()),
            (Some((objects, lock)), Some(key)) => (objects, lock, key),
            _ => return Err(invalid()),
        };
        let binding = Binding::try_open_existing(&objects, snapshot, &key)?.ok_or_else(invalid)?;
        output.write_all(binding.bytes())?;
        each(snapshot, |meta| {
            let (bucket, name) = objects
                .existing_location(&meta.sha256, &meta.mime)?
                .ok_or_else(invalid)?;
            let mut file = bucket.read(name.as_ref())?;
            let before = file.metadata()?;
            if !is_read_only(&file)? || before.len() != meta.bytes {
                return Err(invalid());
            }
            checked_copy(&mut file, &mut output, &key, meta)?;
            let after = file.metadata()?;
            if !same_file(&file, &bucket.read(name.as_ref())?)?
                || after.len() != before.len()
                || after.modified()? != before.modified()?
                || !is_read_only(&file)?
            {
                return Err(invalid());
            }
            Ok(())
        })
    }
}

/// Process an authenticated stream in an unpublished, private scratch folder.
/// Verification discards the plaintext objects as it goes. Restore also reads
/// each completed file back from its final location within the scratch folder.
pub fn recover(
    dir: &Path,
    snapshot: &Connection,
    mut input: impl Read,
    restore: bool,
) -> io::Result<Inventory> {
    let Some(key) = name_key(snapshot)? else {
        return Ok(Inventory::default());
    };
    // Refuse even an empty pre-existing library. This function never admits an
    // object into a live library and never calls Binding::open to invent an ID.
    vapor_os::private_file::create_dir(&dir.join("files"), false)?;
    let objects = Objects::open(dir)?;
    let _lock = objects.admission_lock()?;
    let mut id = [0; 64];
    input.read_exact(&mut id)?;
    let mut binding = objects.files.create("library-id".as_ref())?;
    binding.write_all(&id)?;
    read_only(&binding)?;
    binding.sync_all()?;
    objects.files.sync()?;
    Binding::try_open_existing(&objects, snapshot, &key)?.ok_or_else(invalid)?;
    each(snapshot, |meta| {
        let source = (&mut input).take(meta.bytes);
        if !restore {
            return checked_copy(source, io::sink(), &key, meta);
        }
        let (bucket, name) = objects.location(&meta.sha256, &meta.mime)?;
        let mut object = bucket.create(name.as_ref())?;
        checked_copy(source, &mut object, &key, meta)?;
        read_only(&object)?;
        object.sync_all()?;
        let mut stored = bucket.read(name.as_ref())?;
        if !same_file(&object, &stored)?
            || !is_read_only(&stored)?
            || !matches_digest(&mut stored, &meta.sha256, meta.bytes)?
        {
            return Err(invalid());
        }
        bucket.sync()
    })
}

// spec[impl files.immutable]
fn checked_copy(
    source: impl Read,
    output: impl Write,
    key: &[u8; 32],
    meta: &FileMeta,
) -> io::Result<()> {
    let facts = Facts::copy(source, output, key, meta.bytes)?;
    if facts.id != meta.id
        || facts.sha256 != meta.sha256
        || facts.bytes != meta.bytes
        || facts.blocks != meta.blocks
    {
        return Err(invalid());
    }
    Ok(())
}

fn name_key(db: &Connection) -> io::Result<Option<[u8; 32]>> {
    let present: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND
          (name GLOB 'file_*' OR name='local_file_version'))",
            [],
            |row| row.get(0),
        )
        .map_err(|_| invalid())?;
    if !present {
        return Ok(None);
    }
    db.query_row(
        "SELECT key FROM file_standalone_key WHERE singleton=1",
        [],
        |row| row.get(0),
    )
    .map(Some)
    .map_err(|_| invalid())
}

fn each(
    db: &Connection,
    mut visit: impl FnMut(&FileMeta) -> io::Result<()>,
) -> io::Result<Inventory> {
    let mut inventory = Inventory::default();
    let mut statement = db
        .prepare(
            "SELECT id, kind, bytes, metadata, trash_cycle IS NOT NULL,
            EXISTS(SELECT 1 FROM file_trash t WHERE t.file_id = f.id AND t.cycle = f.trash_cycle)
         FROM file_manifest f WHERE purged_at IS NULL ORDER BY id COLLATE BINARY",
        )
        .map_err(|_| invalid())?;
    let mut rows = statement.query([]).map_err(|_| invalid())?;
    while let Some(row) = rows.next().map_err(|_| invalid())? {
        let metadata = row
            .get_ref(3)
            .map_err(|_| invalid())?
            .as_str()
            .map_err(|_| invalid())?;
        let meta: FileMeta = serde_json::from_str(metadata).map_err(|_| invalid())?;
        let trash = row.get::<_, bool>(4).map_err(|_| invalid())?;
        if meta.id.as_str() != row.get::<_, String>(0).map_err(|_| invalid())?
            || serde_json::to_value(meta.kind)? != row.get::<_, String>(1).map_err(|_| invalid())?
            || i64::try_from(meta.bytes).map_err(|_| invalid())?
                != row.get::<_, i64>(2).map_err(|_| invalid())?
            || trash != row.get::<_, bool>(5).map_err(|_| invalid())?
            || meta.block_size != BLOCK as u64
            || meta.bytes > DEFAULT_MAX_BYTES
            || meta.blocks.len() as u64 != meta.bytes.div_ceil(meta.block_size).max(1)
        {
            return Err(invalid());
        }
        crate::check_name(&meta.name)?;
        visit(&meta)?;
        inventory.files += 1;
        inventory.bytes = inventory
            .bytes
            .checked_add(meta.bytes)
            .ok_or_else(invalid)?;
        inventory.trash += u64::from(trash);
    }
    Ok(inventory)
}
