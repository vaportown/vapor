// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which of a Grok process's open conversations received the last request.

use super::transcript;
use crate::trail;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fmt::Write,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use vapor_os::{private_file::open_regular_below, time::parse_rfc3339_to_unix_ms};

/// A Grok process keeps a writable session lease for every open tab.
/// A single lease identifies its owner. After a reset, or with several
/// tabs, require a prompt from that workspace on a lease held by this
/// exact child. File times, titles, and other processes are not evidence.
/// [sessions.open] [limit.safe]
pub fn current(
    profile: &Path,
    cwd: &str,
    files: &[PathBuf],
    after_ms: Option<u64>,
) -> Option<(String, PathBuf)> {
    let profile = profile.canonicalize().ok()?;
    let leases = profile.join("agent-host/session-leases");
    let owned: BTreeSet<_> = files
        .iter()
        .filter_map(|p| {
            if p.parent()? != leases {
                return None;
            }
            let id = p.file_name()?.to_str()?.strip_suffix(".lock")?;
            trail::uuid(id).then_some(id)
        })
        .collect();
    let first = *owned.first()?;
    let id = if owned.len() == 1 && after_ms.is_none() {
        first.to_owned()
    } else {
        last_request(&profile, cwd, &owned, after_ms.unwrap_or(0))?
    };
    let meta = transcript(&profile, cwd, &id)?;
    Some((id, meta))
}

fn history_file(cwd: &str) -> PathBuf {
    let mut name = String::new();
    for byte in cwd.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            name.push(char::from(byte));
        } else {
            let _ = write!(name, "%{byte:02X}");
        }
    }
    Path::new("sessions")
        .join(name)
        .join("prompt_history.jsonl")
}

/// Parse only the routing fields of a bounded tail. Skip other writers,
/// never a corrupt or incomplete row that could be the most recent one.
fn last_request(profile: &Path, cwd: &str, owned: &BTreeSet<&str>, after: u64) -> Option<String> {
    const WINDOW: u64 = 256 << 10;
    let cwd = Path::new(cwd).canonicalize().ok()?;
    let mut file = open_regular_below(profile, &history_file(cwd.to_str()?)).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(WINDOW)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(WINDOW + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != len.min(WINDOW) || !bytes.ends_with(b"\n") {
        return None;
    }
    last_owner(&bytes, owned, after)
}

fn last_owner(bytes: &[u8], owned: &BTreeSet<&str>, after: u64) -> Option<String> {
    #[derive(Deserialize)]
    struct Entry {
        session_id: String,
        timestamp: String,
        is_bash: bool,
    }
    for line in bytes
        .rsplit(|byte| *byte == b'\n')
        .filter(|l| !l.is_empty())
    {
        let entry: Entry = serde_json::from_slice(line).ok()?;
        if owned.contains(entry.session_id.as_str()) {
            return (!entry.is_bash && parse_rfc3339_to_unix_ms(&entry.timestamp)? > after)
                .then_some(entry.session_id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::fs;
    use vapor_test_support::grok::{self, ASK, request};

    const ID: &str = "018f4b70-45aa-7000-8000-000000000001";

    // [sessions.open] A second pane can use the same project and login.
    #[test]
    fn only_a_prompt_on_the_childs_lease_can_name_a_tab_after_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("test dir-+~._");
        fs::create_dir(&folder).unwrap();
        let cwd = folder.to_str().unwrap();
        let at = 1798814672252;
        let lease = |id| root.join(format!("agent-host/session-leases/{id}.lock"));
        let files = [lease(ID), lease(ASK)];
        let path = grok::snapshot(&root, &folder, ASK, at, &[request("second")]);
        grok::snapshot(&root, &folder, ID, at + 5000, &[request("first")]);
        let found = |after| current(&root, cwd, &files, after);
        assert_eq!(current(&root, cwd, &files[..1], None).unwrap().0, ID);
        assert!(found(None).is_none());
        let history = root.join(history_file(cwd));
        assert!(
            history
                .parent()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("%2Ftest%20dir-%2B~._")
        );
        fs::create_dir_all(history.parent().unwrap()).unwrap();
        let row = |id| {
            format!(
                "{}\n",
                json!({
                    "session_id": id, "timestamp":"2027-01-01T14:44:32.252132Z","is_bash":false
                })
            )
        };
        let other = "018f4b70-45aa-7000-8000-000000000003";
        let rows = row(ID) + &row(ASK) + &row(other);
        fs::write(&history, &rows).unwrap();
        assert_eq!(found(Some(at - 1)), Some((ASK.into(), path)));
        assert!(found(Some(at)).is_none());
        assert!(found(Some(at + 1)).is_none());
        assert!(current(&root, cwd, &[root.join(format!("{ASK}.lock"))], None).is_none());
        fs::write(&history, rows + "{").unwrap();
        assert!(found(None).is_none());
    }

    proptest! {
        #[test]
        fn a_corrupt_history_cannot_invent_a_lease(data in proptest::collection::vec(any::<u8>(), 0..512)) {
            let owned = [ASK].into_iter().collect();
            if let Some(id) = last_owner(&data, &owned, 0) {
                prop_assert_eq!(id, ASK);
            }
        }
    }
}
