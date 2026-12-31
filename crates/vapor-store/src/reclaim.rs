// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Host-local cleanup settings, progress, and removal history.

use crate::{VaporStore, sqlite_ffi::SqliteConn};
use serde::{Deserialize, Serialize};
use vapor_proto::reclaim::{Automatic, Outcome, Run, Schedule};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic: Option<Automatic>,
    #[serde(default)]
    pub scan_start: usize,
    pub jobs: Vec<Job>,
    pub last_apply: Option<Run>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_history: Vec<Run>,
}

impl Settings {
    pub fn policy(&self) -> Automatic {
        // Old pauses did not record their scope. Never undo one on upgrade.
        self.automatic.clone().unwrap_or_else(|| Automatic {
            paused: self.pause_revision != 0,
            suspended: self.worktree_history.first().is_some_and(|run| {
                run.outcomes()
                    .any(|o| matches!(o, Outcome::Removing | Outcome::Stopped))
            }),
            excluded: self
                .jobs
                .iter()
                .filter(|j| j.schedule.project.worktrees)
                .map(|j| j.schedule.project.directory.clone())
                .collect(),
            ..Automatic::default()
        })
    }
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
            automatic: None,
            scan_start: 0,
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

#[cfg(test)]
mod upgrade {
    use super::*;

    // [shepherd.disk]
    #[test]
    fn previously_paused_hosts_never_start_removing_worktrees_on_upgrade() {
        let old = r#"{"pause_revision":2,"jobs":[],"last_apply":null}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert!(!settings.policy().due(u64::MAX));
        assert!(Settings::default().policy().due(0));
        let mut policy = settings.policy();
        policy.paused = false;
        let resumed = Settings {
            automatic: Some(policy),
            ..settings
        };
        let roundtrip: Settings =
            serde_json::from_str(&serde_json::to_string(&resumed).unwrap()).unwrap();
        assert!(roundtrip.policy().due(0));
    }
}
