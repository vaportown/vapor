// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Synthetic Grok Build sessions for the reader, mission, and terminal tests.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use vapor_os::rusqlite::{Connection, params};
use vapor_store::sqlite_ffi::open_raw_for_tests;

pub const ASK: &str = "018f4b70-45aa-7000-8000-000000000002";

fn store(db: &Connection, bytes: &[u8]) -> Vec<u8> {
    let key = Sha256::digest(bytes);
    db.execute(
        "INSERT OR IGNORE INTO cursorDiskKV VALUES(?1, ?2)",
        params![format!("agentKv:blob:{key:x}"), bytes],
    )
    .unwrap();
    key.to_vec()
}

pub fn request(text: &str) -> Value {
    json!({"role":"user","content":[{"type":"text","text":format!("<user_query>\n{text}\n</user_query>")}],
        "providerOptions":{"cursor":{"requestId":ASK}}})
}

pub fn answer(text: &str) -> Value {
    json!({"role":"assistant","content":[{"type":"text","text":text}]})
}

/// A saved branch of a Grok conversation, before its usage report arrives.
pub fn snapshot(
    profile: &Path,
    workspace: &Path,
    session: &str,
    updated_ms: u64,
    rows: &[Value],
) -> PathBuf {
    let dir = profile.join("agent-host/sessions").join(session);
    fs::create_dir_all(&dir).unwrap();
    let db = open_raw_for_tests(dir.join("session.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
        .unwrap();
    let mut root = Vec::new();
    for row in [request("private"), answer("private")].iter().chain(rows) {
        root.extend([10, 32]);
        root.extend(store(&db, &serde_json::to_vec(row).unwrap()));
    }
    root.extend([42, 0]);
    store(&db, &root);
    store(&db, &serde_json::to_vec(&answer("old branch")).unwrap());
    let meta = dir.join("meta.json");
    fs::write(
        &meta,
        json!({"schemaVersion":1, "origin":"host-native","sessionId":session,
        "workspacePaths":[workspace],"updatedAtMs":updated_ms,
        "latestRootBlobIdHex":format!("{:x}", Sha256::digest(&root))})
        .to_string(),
    )
    .unwrap();
    meta
}

/// The command updates its usage in a separate file, including on interruption.
pub fn finish(path: &Path, session: &str, id: &str, calls: u32, out: u32) {
    fs::write(
        path.with_file_name("usage.json"),
        json!({"sessionId":session, "turns":[{"turnId":id,
        "endedAt":"2027-01-01T14:44:32.252132+00:00","modelCalls":calls,
        "modelUsage":{"grok-5-beta":{"inputTokens":20,"outputTokens":out,"cachedReadTokens":3}}}]})
        .to_string(),
    )
    .unwrap();
}
