// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local evidence for setup. Nothing here opens an account or admits a session.
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KIND: &str = "vapor.command-file";
const COMMANDS: [&str; 5] = ["claude", "codex", "agy", "rex", "vapor-browser"];
const MAX_DIRECTORIES: usize = 64;
const MAX_AGE_SECS: u64 = 60;

pub(crate) fn catalog() -> Value {
    json!({
        "version": 1, "scope": "local_process", "kinds": [{
            "kind": KIND, "version": 1, "resource": COMMANDS,
            "fields": {"status": ["found", "not_found_in_search", "unknown"]},
            "probe": "File metadata for absolute directories among the first 64 PATH entries. Relative entries and Windows UNC paths are skipped. Windows checks .exe, .cmd, and .bat. Unix checks executable permission bits.",
            "max_age_secs": MAX_AGE_SECS, "disclosure": "local_only"
        }]
    })
}

pub(crate) fn search_directories(path: Option<&OsStr>) -> Option<(Vec<std::path::PathBuf>, bool)> {
    let path = path.filter(|p| !p.is_empty() && p.len() <= 32768)?;
    let mut directories = std::env::split_paths(path);
    let searched: Vec<_> = directories.by_ref().take(MAX_DIRECTORIES).collect();
    Some((searched, directories.next().is_none()))
}

fn scan(path: Option<&OsStr>) -> [&'static str; COMMANDS.len()] {
    let Some((searched, complete)) = search_directories(path) else {
        return ["unknown"; COMMANDS.len()];
    };
    COMMANDS.map(|name| {
        let mut known = complete;
        for dir in &searched {
            match vapor_os::process::command_file_in(dir, name) {
                Some(true) => return "found",
                None => known = false,
                Some(false) => {}
            }
        }
        if known {
            "not_found_in_search"
        } else {
            "unknown"
        }
    })
}

pub(crate) fn observe() -> Value {
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|time| time.as_secs());
    snapshot(clock, scan_commands)
}

fn scan_commands() -> [&'static str; COMMANDS.len()] {
    bounded_scan(scan).unwrap_or(["unknown"; COMMANDS.len()])
}

pub(crate) fn bounded_scan<T: Send + 'static>(scan: fn(Option<&OsStr>) -> T) -> Option<T> {
    // A mounted directory can stall in metadata(). This worker belongs to the one-shot CLI.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("vapor-command-files".into())
        .spawn(move || {
            let _ = tx.send(scan(std::env::var_os("PATH").as_deref()));
        });
    worker
        .ok()
        .and_then(|_| rx.recv_timeout(Duration::from_millis(250)).ok())
}

fn snapshot(
    observed_at: Option<u64>,
    scan: impl FnOnce() -> [&'static str; COMMANDS.len()],
) -> Value {
    let expires = observed_at.and_then(|time| time.checked_add(MAX_AGE_SECS));
    let statuses = if expires.is_some() {
        scan()
    } else {
        ["unknown"; COMMANDS.len()]
    };
    let facts: Vec<_> = COMMANDS
        .iter()
        .zip(statuses)
        .map(|(name, status)| json!({"kind": KIND, "resource": name, "status": status}))
        .collect();
    json!({"version": 1, "scope": "local_process", "observed_at_secs": observed_at,
        "expires_at_secs": expires, "facts": facts})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_clock_cannot_offer_fresh_evidence() {
        for clock in [None, Some(u64::MAX)] {
            let facts = snapshot(clock, || panic!("invalid clock must skip the probe"));
            assert!(facts["expires_at_secs"].is_null());
            assert!(
                facts["facts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row["status"] == "unknown")
            );
        }
    }

    #[test]
    fn bounded_search_distinguishes_incomplete_from_missing_and_only_returns_known_names() {
        // Keep both inert links on the same filesystem as the test executable.
        let source = std::env::current_exe().unwrap();
        let fixture = tempfile::tempdir_in(source.parent().unwrap()).unwrap();
        for name in ["codex", "codex.exe"] {
            let dest = fixture.path().join(name);
            std::fs::hard_link(&source, dest).unwrap();
        }
        assert_eq!(
            scan(Some(fixture.path().as_os_str())),
            [
                "not_found_in_search",
                "found",
                "not_found_in_search",
                "not_found_in_search",
                "not_found_in_search"
            ]
        );
        let partial =
            std::env::join_paths([std::path::Path::new("relative"), fixture.path()]).unwrap();
        assert_eq!(
            scan(Some(&partial)),
            ["unknown", "found", "unknown", "unknown", "unknown"]
        );
        let long =
            std::env::join_paths(std::iter::repeat_n(fixture.path(), MAX_DIRECTORIES + 1)).unwrap();
        assert_eq!(
            scan(Some(&long)),
            ["unknown", "found", "unknown", "unknown", "unknown"]
        );
        assert_eq!(scan(None), ["unknown"; 5]);
        assert_eq!(catalog()["kinds"][0]["resource"], json!(COMMANDS));
    }
}
