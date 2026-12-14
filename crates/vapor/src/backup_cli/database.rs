// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Online backup copies main only. Neither path opens a live VaporStore: that
//! would migrate data and create a new session-view authority beside the file.

use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use vapor_os::{
    private_file::{self, Create},
    rusqlite::{
        Connection,
        backup::{Backup, StepResult},
    },
};
use vapor_store::sqlite_ffi::{create_backup_target, open_for_backup};

pub(super) const NAME: &str = "quarantined.sqlite";

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the database or its pending edits failed verification",
    )
}

fn pending(db: &Connection) -> io::Result<u64> {
    let tables: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN ('core_tasks','_vapor_outbox')",
        [],
        |row| row.get(0),
    ).map_err(|_| invalid())?;
    let (count, invalid_rows): (i64, i64) = db
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE length(namespace)=0 OR length(table_name)=0
             OR length(pk)=0 OR NOT json_valid(changed_cols_json) OR NOT json_valid(envelope_json))
          FROM _vapor_outbox",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| invalid())?;
    if tables != 2 || invalid_rows != 0 {
        return Err(invalid());
    }
    Ok(count as u64)
}

fn verify(path: &Path, expected: u64) -> io::Result<Connection> {
    let db = open_for_backup(path).map_err(|_| invalid())?;
    let ok: String = db
        .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
        .map_err(|_| invalid())?;
    if ok != "ok"
        || db
            .prepare("PRAGMA foreign_key_check")
            .and_then(|mut stmt| stmt.exists([]))
            .map_err(|_| invalid())?
        || pending(&db)? != expected
    {
        return Err(invalid());
    }
    Ok(db)
}

pub(super) struct Snapshot {
    pub db: Connection,
    pub pending: u64,
    pub bytes: u64,
}

fn stage(path: &Path) -> io::Result<File> {
    let file = private_file::open(path, Create::New)?;
    if !private_file::owned_private_regular(&file)? {
        return Err(io::Error::other("a private staging file is required"));
    }
    Ok(file)
}

fn copy_main(dir: &Path, destination: &Path) -> io::Result<u64> {
    // Only inspect descriptors before opening SQLite. Closing a second descriptor
    // for the same file during the snapshot could release POSIX advisory locks.
    for name in [
        "vapor.db",
        "vapor.db-wal",
        "vapor.db-shm",
        "vapor.db-journal",
    ] {
        match private_file::open_regular_below(dir, name.as_ref()) {
            Err(e) if name != "vapor.db" && e.kind() == io::ErrorKind::NotFound => continue,
            Ok(file) if private_file::owned_private_regular(&file)? => (),
            _ => {
                return Err(io::Error::other(
                    "expected a private local vapor.db and private SQLite journal files",
                ));
            }
        }
    }
    let mut source = open_for_backup(&dir.join("vapor.db")).map_err(|_| invalid())?;
    let tx = source.transaction().map_err(|_| invalid())?;
    let expected = pending(&tx)?;
    let mut target = create_backup_target(destination)?;
    let step = Backup::new(&tx, &mut target)
        .and_then(|backup| backup.step(-1))
        .map_err(|_| {
            io::Error::other("could not copy the SQLite snapshot, check free space and try again")
        })?;
    if !matches!(step, StepResult::Done)
        || !vapor_os::sqlite_files_current(&tx, &[c"main"]).map_err(|_| invalid())?
    {
        return Err(io::Error::other(
            "the local store is busy or was replaced, try again",
        ));
    }
    tx.commit().map_err(|_| invalid())?;
    // A snapshot must stand alone. Changing the journal mode is confined to the
    // unpublished copy, never the original database or its active WAL.
    let mode: String = target
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .map_err(|_| invalid())?;
    if mode != "delete" {
        return Err(invalid());
    }
    target.close().map_err(|_| invalid())?;
    Ok(expected)
}

pub(super) fn capture(dir: &Path, scratch: &Path, mut output: impl Write) -> io::Result<Snapshot> {
    let path = scratch.join(NAME);
    let pending = copy_main(dir, &path)?;
    let db = verify(&path, pending)?;
    let mut file = File::open(&path)?;
    let bytes = file.metadata()?.len();
    output.write_all(&pending.to_be_bytes())?;
    output.write_all(&bytes.to_be_bytes())?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 << 10];
    let mut remaining = bytes;
    while remaining != 0 {
        let size = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..size])?;
        hash.update(&buffer[..size]);
        output.write_all(&buffer[..size])?;
        remaining -= size as u64;
    }
    output.write_all(&hash.finalize())?;
    Ok(Snapshot { db, pending, bytes })
}

pub(super) fn recover(
    scratch: &Path,
    mut input: impl Read,
    archive_len: u64,
) -> io::Result<Snapshot> {
    let path = scratch.join(NAME);
    let pending = read_u64(&mut input)?;
    let bytes = read_u64(&mut input)?;
    if bytes < 512 || bytes > archive_len {
        return Err(invalid());
    }
    let mut file = stage(&path)?;
    if io::copy(&mut (&mut input).take(bytes), &mut file)? != bytes {
        return Err(invalid());
    }
    file.sync_all()?;
    drop(file);
    let mut expected = [0; 32];
    input.read_exact(&mut expected)?;
    let mut hash = Sha256::new();
    if io::copy(&mut fs::File::open(&path)?, &mut hash)? != bytes || hash.finalize()[..] != expected
    {
        return Err(invalid());
    }
    let db = verify(&path, pending)?;
    Ok(Snapshot { db, pending, bytes })
}

pub(super) fn read_u64(mut input: impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}
