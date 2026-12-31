// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Scheduled cleanup is independent of the disk watch and health missions.

use crate::{VaporStore, sqlite_ffi::SqliteConn};
use serde::{Deserialize, Serialize};
use vapor_proto::reclaim::{Run, Schedule};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub checkout: (u64, u64),
    pub repository: (u64, u64),
    pub schedule: Schedule,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Also advances for a pause while an enrollment is being checked.
    pub pause_revision: u64,
    pub jobs: Vec<Job>,
    pub last_apply: Option<Run>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_history: Vec<Run>,
}

fn read(db: &SqliteConn, host: &str) -> Result<Settings, String> {
    let rows = db.query(
        "SELECT settings FROM shepherd_reclaim WHERE host=?1",
        &[host.into()],
    )?;
    match rows.first() {
        None => Ok(Settings::default()),
        Some(row) => serde_json::from_str(&row.get_string(0)).map_err(|e| e.to_string()),
    }
}

impl VaporStore {
    pub fn reclaim(&self, host: &str) -> Result<Settings, String> {
        self.read(|db| read(db, host))
    }

    /// Advance one host's schedule or result only while the settings match.
    pub fn save_reclaim(
        &self,
        host: &str,
        expected: &Settings,
        next: &Settings,
    ) -> Result<bool, String> {
        self.write_tx(|db| {
            if read(db, host)? != *expected {
                return Ok(false);
            }
            let json = serde_json::to_string(next).map_err(|e| e.to_string())?;
            db.execute(
                "INSERT OR REPLACE INTO shepherd_reclaim(host,settings) VALUES(?1,?2)",
                &[host.into(), json.into()],
            )?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::reclaim::Project;

    // [shepherd.disk]
    #[test]
    fn saving_a_late_run_cannot_restore_a_paused_schedule_or_enable_another_host() {
        let db = VaporStore::open_in_memory("here").unwrap();
        let off = Settings::default();
        let on = Settings {
            pause_revision: 0,
            jobs: vec![Job {
                checkout: (1, 2),
                repository: (1, 3),
                schedule: Schedule {
                    project: Project {
                        directory: "/project".into(),
                        idle_days: 7,
                        worktrees: false,
                    },
                    worktrees: vec![],
                    caches: vec![".next/cache".into()],
                    below_bytes: 100,
                    next_check_secs: 3600,
                    last: None,
                },
            }],
            last_apply: None,
            worktree_history: vec![],
        };
        assert_eq!(db.reclaim("here").unwrap(), off);
        assert!(db.save_reclaim("here", &off, &on).unwrap());
        assert_eq!(db.reclaim("here").unwrap(), on);
        assert_eq!(db.reclaim("there").unwrap(), off);
        assert!(db.save_reclaim("here", &on, &off).unwrap());
        assert!(!db.save_reclaim("here", &on, &on).unwrap());
        assert_eq!(db.reclaim("here").unwrap(), off);
    }
}
