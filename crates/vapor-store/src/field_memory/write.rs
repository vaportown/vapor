// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

impl Reader<'_> {
    pub(super) fn commit(&self, write: &MemoryWrite) -> Result<MemoryWriteResult, String> {
        use MemoryWriteResult::{Conflict, Saved, Unavailable};
        if let Some(grant) = &self.grant {
            let allowed = match &write.body {
                MemoryBody::Observation {
                    source: MemorySource::Firsthand,
                    ..
                } => grant.allow_firsthand,
                MemoryBody::Claim { .. } => grant.allow_claims,
                _ => true,
            };
            if !allowed || grant.scope != write.scope {
                return Ok(Unavailable);
            }
        }
        let Some(next) = write.expected_revision.checked_add(1) else {
            return Ok(Unavailable);
        };
        let citation = format!("{}#r{next}", write.reference);
        let mut entry = MemoryEntry {
            receipt: MemoryReceipt {
                reference: citation,
                sequence: 0,
                recorded_at: self.now,
            },
            project: write.project.clone(),
            scope: write.scope.clone(),
            actor: self.actor.clone(),
            producing_pass: self.run.map(str::to_owned),
            reported_at: write.reported_at,
            effective_at: write.effective_at,
            body: write.body.clone(),
            witnesses: Vec::new(),
        };
        let Some(witnesses) = self.witnesses(&entry, &mut 0, 0)? else {
            return Ok(Unavailable);
        };
        entry.witnesses = witnesses;
        if !self.permits_entry(&entry)? {
            return Ok(Unavailable);
        }
        let digest = format!(
            "{:x}",
            Sha256::digest(encode(&(write, &entry.witnesses))?.as_bytes())
        );
        let last = self.db.query_cached(
            "SELECT digest,ref,rev FROM _field_memory_revisions
             WHERE host=?1 AND project=?2 AND actor=?3 AND operation=?4",
            &[
                self.host.into(),
                self.project.into(),
                self.actor.as_str().into(),
                write.operation_id.as_str().into(),
            ],
        )?;
        if let Some(row) = last.first() {
            // Recheck authorization to the old record, including every premise,
            // before acknowledging the existence of its operation or receipt.
            let query = self.exact_query(format!("{}#r{}", row.get_string(1), row.get_i64(2)));
            let Some(old) = self.read(&query, &mut 0, 0)? else {
                return Ok(Unavailable);
            };
            if row.get_string(0) != digest {
                return Ok(Conflict { current: None });
            }
            return Ok(Saved {
                receipt: old.receipt,
            });
        }

        let head = self.db.query_cached(
            "SELECT rev,actor FROM _field_memory_revisions
             WHERE host=?1 AND project=?2 AND ref=?3 ORDER BY rev DESC LIMIT 1",
            &[
                self.host.into(),
                self.project.into(),
                write.reference.as_str().into(),
            ],
        )?;
        let current = match head.first() {
            Some(row) => {
                if row.get_string(1) != self.actor {
                    return Ok(Unavailable);
                }
                let query = self.exact_query(format!("{}#r{}", write.reference, row.get_i64(0)));
                if self.read(&query, &mut 0, 0)?.is_none() {
                    return Ok(Unavailable);
                }
                row.get_i64(0)
            }
            None => 0,
        };
        if i64::from(write.expected_revision) != current {
            return Ok(Conflict {
                current: (current > 0).then(|| format!("{}#r{current}", write.reference)),
            });
        }
        if let Some(g) = &self.grant {
            let updated = self.db.execute_cached(
                "UPDATE _field_memory_grants SET used=used+1 WHERE host=?1 AND project=?2 AND run=?3 AND used<?4",
                &[self.host.into(), self.project.into(), g.run_id.as_str().into(), i64::from(g.max_writes).into()],
            )?;
            if updated == 0 {
                return Ok(Unavailable);
            }
        }
        let row = self.db.query_cached(
            "INSERT INTO _field_memory_revisions(host,project,ref,rev,actor,run,operation,digest,scope,recorded,effective,expires)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) RETURNING seq",
            &[self.host.into(), self.project.into(), write.reference.as_str().into(), i64::from(next).into(),
              self.actor.as_str().into(), self.run.map(str::to_owned).into(), write.operation_id.as_str().into(),
              digest.into(), write.scope.as_str().into(), self.now.into(), write.effective_at.map_or(SqlVal::Null, Into::into),
              self.grant.as_ref().map_or(SqlVal::Null, |g|g.retain_until.into())],
        )?;
        entry.receipt.sequence = row
            .first()
            .ok_or("Field revision was not recorded")?
            .get_i64(0) as u64;
        self.db.execute_cached(
            "UPDATE _field_memory_revisions SET data=?1 WHERE seq=?2",
            &[encode(&entry)?.into(), entry.receipt.sequence.into()],
        )?;
        Ok(Saved {
            receipt: entry.receipt,
        })
    }

    pub(super) fn exact_query(&self, reference: String) -> MemoryRead {
        MemoryRead {
            project: self.project.to_owned(),
            reference,
            known_through: None,
            purpose: None,
            effective_at: None,
        }
    }
}
