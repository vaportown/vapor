// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor stores no files, links, or Forum posts now, and people still have to export
//! what they saved with the version they have. A start and a stop of the daemon must
//! leave the files folder and the saved rows exactly as they were.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use vapor_os::rusqlite::types::Value;
use vapor_store::sqlite_ffi::open_raw_for_tests;

/// Tables that the removed features wrote, with a file that waits in the trash since long ago.
const OLD_TABLES: &str = "
CREATE TABLE file_manifest(id TEXT PRIMARY KEY NOT NULL,kind TEXT NOT NULL,bytes INTEGER NOT NULL,
    metadata TEXT NOT NULL,trash_cycle INTEGER,purged_at INTEGER) WITHOUT ROWID;
CREATE TABLE file_trash(cycle INTEGER PRIMARY KEY AUTOINCREMENT,
    file_id TEXT NOT NULL REFERENCES file_manifest(id),at INTEGER NOT NULL,actor TEXT NOT NULL,
    host TEXT NOT NULL,rule TEXT,notice_id TEXT,noticed_at INTEGER);
CREATE TABLE local_file_intent(seq INTEGER PRIMARY KEY AUTOINCREMENT,once_key TEXT UNIQUE,
    kind TEXT NOT NULL,file_id TEXT NOT NULL,cycle INTEGER,data TEXT NOT NULL DEFAULT '{}',
    retry_at INTEGER NOT NULL DEFAULT 0,delivered INTEGER NOT NULL DEFAULT 0);
CREATE TRIGGER local_file_trashed AFTER UPDATE OF trash_cycle ON file_manifest
WHEN new.trash_cycle IS NOT NULL AND old.trash_cycle IS NOT new.trash_cycle
BEGIN
    INSERT INTO local_file_intent(kind,file_id,cycle) VALUES('purge-notice',new.id,new.trash_cycle);
END;
INSERT INTO file_manifest VALUES('page','page',12,'{\"name\":\"Saved page\"}',NULL,NULL);
INSERT INTO file_trash(file_id,at,actor,host) VALUES('page',1,'person','fixture');
UPDATE file_manifest SET trash_cycle=1;
CREATE TABLE reading_policy(host TEXT PRIMARY KEY,enabled INTEGER NOT NULL,epoch INTEGER NOT NULL);
CREATE TABLE reading_items(id TEXT PRIMARY KEY,url TEXT NOT NULL,markdown TEXT NOT NULL);
CREATE TABLE meeting_notes(host TEXT,session TEXT,id TEXT,data TEXT,PRIMARY KEY(host,session,id));
CREATE TABLE conversation_panels(host TEXT,kind TEXT,id TEXT,data TEXT,PRIMARY KEY(host,kind,id));
INSERT INTO reading_policy VALUES('fixture',2,3);
INSERT INTO reading_items VALUES('a','https://example.org/a','Saved article');
INSERT INTO meeting_notes VALUES('fixture','task','note','{\"text\":\"Saved note\"}');
INSERT INTO conversation_panels VALUES('fixture','session','task','{\"tabs\":[]}');
CREATE TABLE IF NOT EXISTS plugin_forum__threads(id TEXT PRIMARY KEY,project TEXT NOT NULL,
    title TEXT NOT NULL,status TEXT NOT NULL,created_by TEXT NOT NULL,hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',created_at_secs INTEGER NOT NULL,
    updated_at_secs INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS plugin_forum__posts(id TEXT PRIMARY KEY,thread_id TEXT NOT NULL,
    project TEXT NOT NULL,author TEXT NOT NULL,body TEXT NOT NULL,hlc TEXT NOT NULL,
    envelope_json TEXT NOT NULL DEFAULT '{}',created_at_secs INTEGER NOT NULL);
INSERT INTO plugin_forum__threads(id,project,title,status,created_by,hlc,created_at_secs,updated_at_secs)
    VALUES('t','books','Saved thread','open','person','1',1,1);
INSERT INTO plugin_forum__posts(id,thread_id,project,author,body,hlc,created_at_secs)
    VALUES('p','t','books','person','Saved post','1',1);
";

fn folder(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut waiting = vec![root.to_path_buf()];
    while let Some(dir) = waiting.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                waiting.push(path.clone());
                found.insert(path, None);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path, Some(bytes));
            }
        }
    }
    found
}

/// Every saved row, and the schema that holds it.
fn saved(path: &Path) -> Vec<String> {
    let db = open_raw_for_tests(path).unwrap();
    let strings = |sql: &str| -> Vec<String> {
        let mut query = db.prepare(sql).unwrap();
        let rows = query.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let ours = "(tbl_name LIKE 'file%' OR tbl_name LIKE 'local_file%' OR tbl_name LIKE 'reading%'
                 OR tbl_name IN ('meeting_notes','conversation_panels','plugin_forum__threads',
                                 'plugin_forum__posts'))";
    let mut out = strings(&format!(
        "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND {ours} ORDER BY name"
    ));
    for table in strings(&format!(
        "SELECT name FROM sqlite_master WHERE type='table' AND {ours} ORDER BY name"
    )) {
        let mut query = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns = query.column_count();
        let mut rows: Vec<String> = query
            .query_map([], |row| {
                (0..columns)
                    .map(|i| row.get::<_, Value>(i))
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .map(|row| format!("{table}: {:?}", row.unwrap()))
            .collect();
        rows.sort();
        out.extend(rows);
    }
    out
}

/// Starts the daemon, asks for the routes that went, and stops it.
fn start_and_stop(home: &Path, state: &Path) {
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_vapord"))
        .args(["--listen", "127.0.0.1:0", "--probe-interval-secs", "0"])
        .arg("--state")
        .arg(state)
        .env_clear()
        .env("HOME", home)
        .env("PATH", home)
        .env("DO_NOT_TRACK", "1")
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(daemon.stderr.take().unwrap());
    let mut seen = String::new();
    let address = loop {
        let mut line = String::new();
        assert_ne!(log.read_line(&mut line).unwrap(), 0, "{seen}");
        seen.push_str(&line);
        if let Some((_, address)) = line.split_once("listening on http://") {
            break address.trim().to_owned();
        }
    };
    for path in [
        "/v2/files",
        "/v1/links/list",
        "/v1/notes/list",
        "/v1/forum/snapshot",
    ] {
        let mut socket = TcpStream::connect(&address).unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 404"), "{path}: {answer}");
    }
    let stopped = Command::new("/bin/kill")
        .arg(daemon.id().to_string())
        .status()
        .unwrap();
    assert!(stopped.success());
    log.read_to_string(&mut seen).unwrap();
    daemon.wait().unwrap();
    assert!(seen.contains("shutting down"), "{seen}");
}

#[test]
fn a_start_and_a_stop_leave_what_removed_features_saved_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let database = data.join("vapor.db");
    drop(vapor_store::VaporStore::open(&database, "fixture").unwrap());

    let object = data.join("files/objects/7a/7a5e");
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::write(object, "a saved page").unwrap();
    open_raw_for_tests(&database)
        .unwrap()
        .execute_batch(OLD_TABLES)
        .unwrap();

    let files = folder(&data.join("files"));
    let rows = saved(&database);
    for kept in ["Saved page", "Saved article", "Saved thread", "Saved post"] {
        assert!(rows.iter().any(|row| row.contains(kept)), "{kept}");
    }

    start_and_stop(home.path(), &data.join("tasks.json"));

    assert_eq!(folder(&data.join("files")), files);
    assert_eq!(saved(&database), rows);
    drop(vapor_store::VaporStore::open(&database, "fixture").unwrap());
}
