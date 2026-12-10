// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local queue events wait in until vapord sends them: one JSON event per line in
//! `<state>/telemetry/spool.jsonl`, capped at [`MAX_SPOOL_BYTES`]. A full spool drops new
//! events; a failed send drops what it took.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use vapor_os::private_file::{self, Create};

/// The most bytes the spool holds.
pub const MAX_SPOOL_BYTES: u64 = 256 * 1024;
/// The most events one `/t/batch` request carries (C3 accepts 100).
pub const MAX_BATCH_EVENTS: usize = 100;
/// The most bytes one `/t/batch` body carries (C3 accepts 256 KB).
pub const MAX_BATCH_BYTES: usize = 200 * 1024;

fn spool_path(dir: &Path) -> PathBuf {
    dir.join("spool.jsonl")
}

fn taken_path(dir: &Path) -> PathBuf {
    dir.join("spool.sending.jsonl")
}

/// Appends one event. `Ok(false)` when the spool is full and the event was dropped.
pub fn append(dir: &Path, event: &Value) -> io::Result<bool> {
    let mut line = serde_json::to_vec(event).map_err(io::Error::other)?;
    line.push(b'\n');
    private_file::create_dir(dir, true)?;
    let path = spool_path(dir);
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size + line.len() as u64 > MAX_SPOOL_BYTES {
        return Ok(false);
    }
    // One write of the whole line, so lines from two processes never interleave.
    private_file::open(&path, Create::Append)?.write_all(&line)?;
    Ok(true)
}

/// Takes every queued event, leaving the spool empty. Lines that are not JSON objects
/// are dropped.
pub fn take(dir: &Path) -> Vec<Value> {
    let taken = taken_path(dir);
    // A send that stopped part way left its file: take it with the rest.
    let mut bytes = std::fs::read(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    if std::fs::rename(spool_path(dir), &taken).is_ok() {
        bytes.extend(std::fs::read(&taken).unwrap_or_default());
        let _ = std::fs::remove_file(&taken);
    }
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(Value::is_object)
        .take(MAX_SPOOL_BYTES as usize / 64)
        .collect()
}

/// Removes every queued event.
pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(spool_path(dir));
    let _ = std::fs::remove_file(taken_path(dir));
}

/// `events` as `/t/batch` bodies within the event and byte limits. An event too large
/// for any body is dropped.
pub fn batches(events: Vec<Value>) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut size = 0;
    let finish = |current: &mut Vec<String>, bodies: &mut Vec<Vec<u8>>| {
        if !current.is_empty() {
            bodies.push(format!("{{\"batch\":[{}]}}", current.join(",")).into_bytes());
            current.clear();
        }
    };
    for event in events {
        let Ok(text) = serde_json::to_string(&event) else {
            continue;
        };
        if text.len() + 16 > MAX_BATCH_BYTES {
            continue;
        }
        if current.len() == MAX_BATCH_EVENTS || size + text.len() + 16 > MAX_BATCH_BYTES {
            finish(&mut current, &mut bodies);
            size = 0;
        }
        size += text.len() + 1;
        current.push(text);
    }
    finish(&mut current, &mut bodies);
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vapor-telemetry-spool-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn appends_then_takes_everything_once() {
        let dir = temp("take");
        assert!(append(&dir, &json!({"event":"a"})).unwrap());
        assert!(append(&dir, &json!({"event":"b"})).unwrap());
        let taken = take(&dir);
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[1]["event"], "b");
        assert!(take(&dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_spool_drops_new_events() {
        let dir = temp("cap");
        let big = json!({"event":"x","pad":"p".repeat(10_000)});
        let mut kept = 0;
        for _ in 0..40 {
            if append(&dir, &big).unwrap() {
                kept += 1;
            }
        }
        assert!(kept < 40);
        let size = std::fs::metadata(spool_path(&dir)).unwrap().len();
        assert!(size <= MAX_SPOOL_BYTES);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batches_respect_event_and_byte_limits() {
        let events: Vec<Value> = (0..250).map(|i| json!({"event":"e","i":i})).collect();
        let bodies = batches(events);
        assert_eq!(bodies.len(), 3);
        let first: Value = serde_json::from_slice(&bodies[0]).unwrap();
        assert_eq!(first["batch"].as_array().unwrap().len(), 100);
        let big: Vec<Value> = (0..30)
            .map(|_| json!({"event":"e","pad":"p".repeat(20_000)}))
            .collect();
        for body in batches(big) {
            assert!(body.len() <= MAX_BATCH_BYTES);
        }
    }
}
