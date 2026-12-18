// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The local desktop gives Rex a reading order, never labels or commands.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const FEATURE: &str = "rex-session-grid-v1";
pub const PATH: &str = "/v1/rex/session-grid";
pub const MAX_BYTES: usize = 512 * 1024;
pub const MAX_CELLS: usize = 512;

#[derive(Clone, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cell {
    pub task_id: String,
    pub session_id: String,
    pub block_id: String,
    pub pid: u32,
}

impl Cell {
    /// Match a single registration. A label, window, or project is not an identity.
    pub fn local(task: &crate::TaskRecord, host: &crate::HostId) -> Option<Self> {
        if matches!(
            task.state,
            crate::TaskState::Exited | crate::TaskState::Failed
        ) {
            return None;
        }
        Self::registration(task, host)
    }

    /// Recovery must identify the lost wrapper after its row leaves the grid.
    pub fn registration(task: &crate::TaskRecord, host: &crate::HostId) -> Option<Self> {
        if task.host_id.as_ref() != Some(host) {
            return None;
        }
        let cell = Self {
            task_id: task.id.clone(),
            session_id: task.session_id.as_ref()?.0.clone(),
            block_id: task.rex_block.clone()?,
            pid: task.pid?,
        };
        cell.valid().then_some(cell)
    }

    fn valid(&self) -> bool {
        // The Mission owns its pass. It is not a cell in the Sessions grid.
        self.pid > 0
            && !self.session_id.starts_with("mission-")
            && [&self.task_id, &self.session_id, &self.block_id]
                .into_iter()
                .all(|id| crate::chapters::id(id))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Grid {
    pub host_id: String,
    pub rows: Vec<Cell>,
}

impl Grid {
    #[must_use]
    pub fn valid(&self) -> bool {
        let mut tasks = HashSet::new();
        let mut blocks = HashSet::new();
        crate::chapters::id(&self.host_id)
            && self.rows.len() <= MAX_CELLS
            && self.rows.iter().all(|cell| {
                cell.valid() && tasks.insert(&cell.task_id) && blocks.insert(&cell.block_id)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_the_desktop_fixture_without_accepting_titles_commands_or_ambiguous_panes() {
        let row = json!({"task_id":"a","session_id":"a","block_id":"block:a","pid":456});
        let request = |rows| json!({"host_id":"studio","rows":rows});
        let valid = |value| serde_json::from_value::<Grid>(value).is_ok_and(|g| g.valid());
        assert!(valid(request(vec![row.clone()])));
        for (field, value) in [
            ("title", json!("manual title")),
            ("command", json!("run")),
            ("session_id", json!("mission-system")),
            ("pid", json!(0)),
            ("pid", json!(-1)),
            ("task_id", json!("bad\nid")),
            ("block_id", json!("a".repeat(257))),
        ] {
            let mut bad = row.clone();
            bad[field] = value;
            assert!(!valid(request(vec![bad])));
        }
        for field in ["block_id", "task_id"] {
            let mut changed = row.clone();
            changed[field] = json!("different");
            assert!(!valid(request(vec![row.clone(), changed])));
        }
    }
}
