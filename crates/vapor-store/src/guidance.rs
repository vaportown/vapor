// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::VaporStore;
use vapor_proto::{
    ProviderKind,
    guidance::{Entry, Instruction},
};

const STALE: &str = "The instruction changed. Read vapor guidance before editing it.";

impl VaporStore {
    /// A person can see both revisions for a topic. A project instruction
    /// never widens the audience of an instruction for all projects.
    pub fn guidance(
        &self,
        project: &str,
        client: Option<ProviderKind>,
    ) -> Result<Vec<Entry>, String> {
        self.read(|db| {
            let mut entries = Vec::new();
            for row in db.query_cached(
                "SELECT project='',topic,revision,instruction FROM guidance
                 WHERE project IN ('',?1) ORDER BY topic,project",
                &[project.into()],
            )? {
                let instruction = row
                    .json(3)
                    .map_err(|_| "Vapor could not read an instruction.")?;
                if let Some(client) = client
                    && !matches!(&instruction, Instruction::Share { clients, .. } if clients.contains(&client))
                {
                    continue;
                }
                entries.push(Entry {
                    global: row.get_i64(0) != 0,
                    topic: row.get_string(1),
                    revision: row.get_u64(2),
                    instruction,
                });
            }
            Ok(entries)
        })
    }

    pub fn edit_guidance(&self, project: &str, edit: &Entry) -> Result<Entry, String> {
        edit.validate()?;
        let scope = if edit.global {
            ""
        } else if project.is_empty() {
            return Err("Choose a project folder.".into());
        } else {
            project
        };
        self.write_tx(|db| {
            let topic = edit.topic.as_str();
            let current = db.query_cached(
                "SELECT revision,instruction FROM guidance WHERE project=?1 AND topic=?2",
                &[scope.into(), topic.into()],
            )?;
            let revision = edit.revision + 1;
            if let Some(row) = current.first() {
                let before = row.get_u64(0);
                let instruction: Instruction = row
                    .json(1)
                    .map_err(|_| "Vapor could not read an instruction.")?;
                // A repeated edit after a lost reply must not advance the revision.
                if before == revision && instruction == edit.instruction {
                    return Ok(Entry {
                        revision,
                        ..edit.clone()
                    });
                }
                if before != edit.revision
                    || instruction == Instruction::Revoke && edit.instruction == Instruction::Revoke
                {
                    return Err(STALE.into());
                }
            } else if edit.revision != 0 {
                return Err(STALE.into());
            }
            let data = serde_json::to_string(&edit.instruction)
                .map_err(|_| "Vapor could not save the instruction.")?;
            db.execute_cached(
                "INSERT OR REPLACE INTO guidance(project,topic,revision,instruction)
                 VALUES (?1,?2,?3,?4)",
                &[scope.into(), topic.into(), revision.into(), data.into()],
            )?;
            Ok(Entry {
                revision,
                ..edit.clone()
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [field.project]
    #[test]
    fn a_revoke_outlives_restart_and_blocks_late_edits() {
        let dir = crate::TestDir::new("guidance");
        let path = dir.join("store");
        let db = VaporStore::open(&path, "here").unwrap();
        let other = VaporStore::open(&path, "here").unwrap();
        let scope = "project";
        let create = Entry {
            topic: "release.test".into(),
            global: false,
            revision: 0,
            instruction: Instruction::Share {
                clients: vec![ProviderKind::Claude],
                text: "Use a disposable guest.".into(),
            },
        };
        let saved = db.edit_guidance(scope, &create).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(other.edit_guidance(scope, &create).unwrap(), saved);
        let revoke = Entry {
            instruction: Instruction::Revoke,
            ..saved.clone()
        };
        let revoked = other.edit_guidance(scope, &revoke).unwrap();
        assert_eq!(revoked.revision, 2);
        assert_eq!(db.edit_guidance(scope, &revoke).unwrap(), revoked);
        assert!(db.edit_guidance(scope, &saved).is_err());
        drop(other);
        drop(db);

        let reopened = VaporStore::open(&path, "here").unwrap();
        assert!(reopened.edit_guidance(scope, &create).is_err());
        assert!(
            reopened
                .guidance(scope, Some(ProviderKind::Claude))
                .unwrap()
                .is_empty()
        );
        assert_eq!(reopened.guidance(scope, None).unwrap(), vec![revoked]);
        let restore = Entry {
            revision: 2,
            ..create
        };
        assert_eq!(reopened.edit_guidance(scope, &restore).unwrap().revision, 3);
        assert!(reopened.edit_guidance(scope, &revoke).is_err());
    }
}
