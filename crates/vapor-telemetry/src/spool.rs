// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local queue events wait in until vapord sends them: one JSON event per line in
//! `<state>/telemetry/spool.jsonl`, capped at [`MAX_SPOOL_BYTES`]. A full spool drops new
//! events. A failed send leaves its UUIDs in place for the next attempt.

use std::io::{self, Read, Write};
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
#[cfg(test)]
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

/// One immutable prefix. No lock or network handle survives the call.
pub struct Batch {
    path: PathBuf,
    prefix: Vec<u8>,
    pub body: Vec<u8>,
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = private_file::open_regular(path)?;
    if !private_file::owned_private_regular(&file)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_SPOOL_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SPOOL_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

// spec[impl telemetry.consent.opt-out] spec[impl telemetry.identity.anonymous]
// A stale writer from a previous release, old install, or interrupted write
// cannot attach rows to a fresh identity. Bound offline retries to seven days.
fn eligible(line: &[u8], install: &str, now: u64) -> bool {
    if line.len() + 16 > MAX_BATCH_BYTES || !line.ends_with(b"\n") {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    v["distinct_id"] == install
        && v["uuid"].as_str().is_some_and(crate::fsutil::is_uuid)
        && v["properties"]["$process_person_profile"] == false
        && v["timestamp"]
            .as_str()
            .and_then(crate::time::parse_rfc3339_to_unix_secs)
            .is_some_and(|ts| ts <= now.saturating_add(300) && now.saturating_sub(ts) <= 7 * 86400)
        && matches!(
            v["event"].as_str(),
            Some(
                "app_daily_active"
                    | "install_first_run"
                    | "feature_used"
                    | "session_started"
                    | "rotation_performed"
                    | "command_run"
                    | "update_checked"
                    | "update_applied"
                    | "update_lifecycle"
                    | "$exception"
            )
        )
}

/// Caller holds the consent lock. Recover a file left by the former sender first.
pub(crate) fn next(dir: &Path, install: &str, now: u64) -> io::Result<Option<Batch>> {
    for path in [taken_path(dir), spool_path(dir)] {
        let bytes = match read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        let mut body = br#"{"batch":["#.to_vec();
        let mut count = 0;
        let mut end = 0;
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            if eligible(line, install, now) {
                if count == MAX_BATCH_EVENTS || body.len() + line.len() + 2 > MAX_BATCH_BYTES {
                    break;
                }
                if count != 0 {
                    body.push(b',');
                }
                body.extend_from_slice(&line[..line.len() - 1]);
                count += 1;
            }
            end += line.len();
        }
        if count == 0 {
            std::fs::remove_file(&path)?;
            continue;
        }
        body.extend_from_slice(b"]}");
        return Ok(Some(Batch {
            path,
            prefix: bytes[..end].to_vec(),
            body,
        }));
    }
    Ok(None)
}

impl Batch {
    /// Ignore a late reply after a reset or another sender's acknowledgment.
    /// A producer can append during the request. Preserve its entire suffix.
    pub(crate) fn acknowledge(self, dir: &Path) -> io::Result<bool> {
        if self.path.parent() != Some(dir) {
            return Ok(false);
        }
        let bytes = read(&self.path)?;
        let Some(remaining) = bytes.strip_prefix(self.prefix.as_slice()) else {
            return Ok(false);
        };
        if remaining.is_empty() {
            std::fs::remove_file(&self.path)?;
        } else {
            crate::fsutil::write_private_atomic(&self.path, remaining)?;
        }
        Ok(true)
    }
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

    fn row(index: usize) -> Value {
        json!({"event":"command_run","distinct_id":"current","uuid":crate::fsutil::uuid_v4(),
            "timestamp":crate::time::rfc3339(1000),"properties":{"$process_person_profile":false,"index":index}})
    }

    #[test]
    fn acknowledgment_removes_only_the_confirmed_prefix() {
        let dir = temp("prefix");
        for i in 0..201 {
            assert!(append(&dir, &row(i)).unwrap());
        }
        let pending = || next(&dir, "current", 1000).unwrap().unwrap();
        let lost = pending();
        let retry = pending();
        assert_eq!(lost.body, retry.body);
        assert!(append(&dir, &row(201)).unwrap());
        assert!(retry.acknowledge(&dir).unwrap());
        assert!(!lost.acknowledge(&dir).unwrap());
        let batch = pending();
        let contents: Value = serde_json::from_slice(&batch.body).unwrap();
        assert_eq!(contents["batch"][0]["properties"]["index"], 100);
        assert_eq!(contents["batch"].as_array().unwrap().len(), 100);
        assert!(batch.acknowledge(&dir).unwrap());
        let pending_body_for_test = pending().body;
        assert_eq!(take(&dir), {
            let v: Value = serde_json::from_slice(&pending_body_for_test).unwrap();
            v["batch"].as_array().unwrap().clone()
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn interrupted_old_sender_bad_lines_expiry_and_identity_changes() {
        let dir = temp("recover");
        append(&dir, &row(0)).unwrap();
        std::fs::rename(spool_path(&dir), taken_path(&dir)).unwrap();
        let batch = next(&dir, "current", 1000).unwrap().unwrap();
        assert!(batch.acknowledge(&dir).unwrap());
        let mut wrong = row(1);
        wrong["distinct_id"] = "revoked".into();
        append(&dir, &wrong).unwrap();
        let mut expired = row(2);
        expired["timestamp"] = crate::time::rfc3339(0).into();
        append(&dir, &expired).unwrap();
        private_file::open(&spool_path(&dir), Create::Append)
            .unwrap()
            .write_all(b"{bad\n")
            .unwrap();
        let good = row(3);
        append(&dir, &good).unwrap();
        let batch = next(&dir, "current", 7 * 86400 + 1).unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&batch.body).unwrap(),
            json!({"batch":[good]})
        );
        clear(&dir);
        append(&dir, &row(4)).unwrap();
        assert!(!batch.acknowledge(&dir).unwrap());
        assert!(next(&dir, "other", 1000).unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batches_respect_the_byte_limit() {
        let dir = temp("bytes");
        for i in 0..12 {
            let mut event = row(i);
            event["pad"] = "p".repeat(20_000).into();
            assert!(append(&dir, &event).unwrap());
        }
        let mut count = 0;
        while let Some(batch) = next(&dir, "current", 1000).unwrap() {
            assert!(batch.body.len() <= MAX_BATCH_BYTES);
            let v: Value = serde_json::from_slice(&batch.body).unwrap();
            count += v["batch"].as_array().unwrap().len();
            assert!(batch.acknowledge(&dir).unwrap());
        }
        assert_eq!(count, 12);
        let _ = std::fs::remove_dir_all(dir);
    }
}
