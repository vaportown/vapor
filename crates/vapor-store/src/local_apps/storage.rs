// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The library has its own database. Its signer and items never enter a sync
//! queue. The version floor survives removal of the last copy of a design.

use super::{Change, Library, Result, Stored};
use crate::sqlite_ffi::SqliteConn;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::path::Path;
use std::time::Duration;
use vapor_os::private_file::prepare_app_database;
use vapor_os::rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use vapor_proto::local_apps::{AppsCommand, AppsReply, AppsRequest};
use vapor_proto::portable_app::AppRelease;

const MAX_DATA: usize = 4 * 1024 * 1024;
const DATABASE: &str = "Could not open your apps. Check the app folder and try again.";
const SAVE: &str = "Could not save your apps. Check the available space and try again.";
const SIGNER: &str = "Could not open the signing key for your apps.";
const STALE: &str = "Your apps changed. Reload and try again.";

fn random() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Could not create an ID.")?;
    Ok(bytes)
}

pub fn id() -> Result<String> {
    random().map(|bytes| crate::hex_encode(&bytes))
}

// A first launch can stop after creating the file or enabling WAL, before
// the transaction that creates the schema and signer commits. Only resume
// on an untouched SQLite file, never on a damaged or foreign library.
fn uninitialized(db: &Connection) -> Result<bool> {
    let number = |name| {
        db.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
            .map_err(|_| DATABASE)
    };
    Ok(number("user_version")? == 0
        && number("application_id")? == 0
        && number("schema_version")? == 0
        && matches!(number("page_count")?, 0 | 1)
        && number("freelist_count")? == 0
        && db
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM main.sqlite_schema)",
                [],
                |row| row.get(0),
            )
            .map_err(|_| DATABASE)?)
}

fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE signer (id INTEGER PRIMARY KEY CHECK(id=1), key BLOB NOT NULL);
        CREATE TABLE library (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
                              apps BLOB NOT NULL, review BLOB);
        CREATE TABLE versions (publisher TEXT NOT NULL, app TEXT NOT NULL,
                              version INTEGER NOT NULL, digest TEXT NOT NULL,
                              PRIMARY KEY (publisher,app)) WITHOUT ROWID;
        PRAGMA user_version=1;
    ",
    )
    .map_err(|_| SAVE)?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| SIGNER)?;
    db.execute("INSERT INTO signer VALUES(1,?1)", [key.as_ref()])
        .map_err(|_| SAVE)?;
    // Avoid reusing a stale revision after changing libraries. Leave headroom
    // for increments and exact representation by all native JSON clients.
    let revision = u128::from_le_bytes(random()?) as i64 & ((1 << 48) - 1);
    db.execute(
        "INSERT INTO library VALUES(1,?1,?2,NULL)",
        params![revision + 1, b"[]".as_slice()],
    )
    .map_err(|_| SAVE)?;
    Ok(())
}

fn load(db: &Connection) -> Result<Library> {
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|_| DATABASE)?;
    if version != 1 {
        return Err("This version of Vapor cannot open the app library.");
    }
    let key = db
        .query_row(
            "SELECT key FROM signer WHERE id=1 AND length(key)<=256",
            [],
            |row| {
                row.get_ref(0).map(|key| {
                    key.as_blob()
                        .ok()
                        .and_then(|bytes| Ed25519KeyPair::from_pkcs8(bytes).ok())
                })
            },
        )
        .map_err(|_| SIGNER)?
        .ok_or(SIGNER)?;
    let publisher = crate::hex_encode(key.public_key().as_ref());
    let (revision, review, apps): (i64, Option<Vec<u8>>, Vec<u8>) = db
        .query_row(
            "SELECT revision, review, apps FROM library WHERE id=1 AND length(apps)<=?1
         AND (review IS NULL OR length(review)=32)",
            [MAX_DATA as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| DATABASE)?;
    let apps: Vec<Stored> = serde_json::from_slice(&apps).map_err(|_| DATABASE)?;
    if apps.len() > super::MAX_APPS || apps.iter().any(|app| !app.valid()) {
        return Err(DATABASE);
    }
    Ok(Library {
        revision: revision.try_into().map_err(|_| DATABASE)?,
        key,
        publisher,
        review,
        apps,
    })
}

// spec[impl app.revision.update]
pub fn check_version(db: &Connection, release: &AppRelease) -> Result<()> {
    let previous: Option<(u32, String)> = db
        .query_row(
            "SELECT version,digest FROM versions WHERE publisher=?1 AND app=?2",
            [&release.publisher, &release.definition.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| DATABASE)?;
    if let Some((version, digest)) = previous {
        if version > release.definition.version {
            return Err("You have already used a newer version of this app.");
        }
        if version == release.definition.version && digest != release.digest {
            return Err("You have already used a different design with this version number.");
        }
    }
    Ok(())
}

pub fn remember(db: &Connection, release: &AppRelease) -> Result<()> {
    check_version(db, release)?;
    db.execute(
        "INSERT INTO versions(publisher,app,version,digest) VALUES(?1,?2,?3,?4)
         ON CONFLICT(publisher,app) DO UPDATE SET version=excluded.version,digest=excluded.digest",
        params![
            release.publisher,
            release.definition.id,
            release.definition.version,
            release.digest
        ],
    )
    .map_err(|_| SAVE)?;
    Ok(())
}

pub fn execute(directory: &Path, request: AppsRequest) -> Result<AppsReply> {
    let list = matches!(request.command, AppsCommand::List);
    // A stale command after a move or removal must never initialize a new
    // library, even if a client retained the former revision.
    if !list
        && (request.revision.is_none()
            || !directory
                .join("apps.db")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file()))
    {
        return Err(STALE);
    }
    // Two windows can open Apps together on first launch. Keep another window
    // from reading a new, empty file before its schema and signer commit.
    // Release the guard immediately for initialized libraries. SQLite orders
    // all subsequent commands, including those from other processes.
    static FIRST_OPEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = FIRST_OPEN.lock().map_err(|_| DATABASE)?;
    let (path, _) = prepare_app_database(directory).map_err(|_| DATABASE)?;
    let db = SqliteConn::open_observer(&path).map_err(|_| DATABASE)?;
    db.set_busy_timeout(Duration::from_secs(2))
        .map_err(|_| DATABASE)?;
    let mut db = db.into_companion_connection();
    let first_open = list && uninitialized(&db)?;
    if first_open {
        // Leave the guard in its original scope so it outlives the connection
        // and SQLite's cleanup of the first journal.
        db.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|_| DATABASE)?;
    } else {
        drop(guard);
    }
    // Bound the separate version history as well as the app snapshot.
    db.execute_batch(
        "PRAGMA synchronous=FULL; PRAGMA secure_delete=ON; PRAGMA max_page_count=4096;",
    )
    .map_err(|_| DATABASE)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| DATABASE)?;
    // A different process could have committed initialization before we
    // acquired the write lock. Keep its signer and revision in that case.
    if first_open && uninitialized(&tx)? {
        initialize(&tx)?;
    }
    let mut library = load(&tx)?;
    if !list && request.revision != Some(library.revision) {
        return Err(STALE);
    }
    let mut reply = AppsReply {
        revision: library.revision,
        apps: Vec::new(),
        focus: None,
        review: None,
        file: None,
    };
    let change = library.run(&tx, request.command, &mut reply)?;
    if matches!(change, Change::Review) {
        tx.execute("UPDATE library SET review=?1 WHERE id=1", [library.review])
            .map_err(|_| SAVE)?;
    } else if matches!(change, Change::Library) {
        let data = serde_json::to_vec(&library.apps).map_err(|_| SAVE)?;
        if data.len() > MAX_DATA {
            return Err("Your app library is full. Remove an item before adding more.");
        }
        reply.revision = library.revision.checked_add(1).ok_or(SAVE)?;
        tx.execute(
            "UPDATE library SET revision=?1, apps=?2, review=NULL WHERE id=1",
            params![i64::try_from(reply.revision).map_err(|_| SAVE)?, data],
        )
        .map_err(|_| SAVE)?;
    }
    if !vapor_os::sqlite_files_current(&tx, &[c"main"]).map_err(|_| DATABASE)? {
        return Err(DATABASE);
    }
    tx.commit().map_err(|_| SAVE)?;
    reply.apps = library
        .apps
        .into_iter()
        .map(|app| app.snapshot(&library.publisher))
        .collect();
    Ok(reply)
}
