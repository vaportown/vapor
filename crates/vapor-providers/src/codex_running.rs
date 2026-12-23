// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a Codex conversation runs with, from the newest turn in its record.

use crate::claude_running::Running;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Codex writes the settings at the start of each turn, so the end of the record has them.
const TAIL: u64 = 8 << 20;

pub fn running(path: &Path) -> Option<Running> {
    newest(path, |row| {
        let turn = &row["payload"];
        let text = |key: &str| turn[key].as_str().map(str::to_owned);
        (row["type"] == "turn_context").then(|| Running {
            model: text("model"),
            effort: text("effort"),
            ultracode: false,
        })
    })
}

/// The newest row near the end of the record at `path` that `take` finds something in.
pub(crate) fn newest<T>(path: &Path, take: impl Fn(&Value) -> Option<T>) -> Option<T> {
    let mut file = vapor_os::private_file::open_regular(path).ok()?;
    let from = file.metadata().ok()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    bytes
        .rsplit(|byte| *byte == b'\n')
        .find_map(|line| take(&serde_json::from_slice(line).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_turn_says_what_the_conversation_runs_with() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"turn_context","payload":{"model":"old","effort":"low"}}"#,
                "\n",
                r#"{"type":"turn_context","payload":{"model":"gpt-6-sol","effort":"xhigh"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"model":"other"}}"#,
                "\n{\"type\":\"turn_co",
            ),
        )
        .unwrap();
        let found = running(&path).unwrap();
        assert_eq!(found.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(found.effort.as_deref(), Some("xhigh"));
    }
}
