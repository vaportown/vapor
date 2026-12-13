// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::field_evidence::{
    EvidenceOrder, EvidencePage, EvidenceSearch, MAX_PAGE_BYTES, PAGE_PINS,
};

impl VaporStore {
    // spec[impl field.agents.visibility+2]
    /// Resolve only the supplied exact pins under one current authority, source and policy snapshot.
    pub fn search_field_memory(
        &self,
        host: &str,
        run: Option<&str>,
        query: &EvidenceSearch,
        clock: impl Fn() -> u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<EvidencePage>, String> {
        if !query.valid() {
            return Ok(None);
        }
        let started = std::time::Instant::now();
        self.field_transaction(host, None, |db| {
            let now = clock();
            expire(db, now)?;
            let scope = query.read(&query.pins[query.offset]);
            let Some(reader) = Reader::for_disclosure(db, host, &scope, run, now, check)? else {
                return Ok(None);
            };
            let mut page = EvidencePage {
                rows: Vec::new(),
                next_offset: query.next_offset(),
            };
            let grant_deadline = reader.valid_until.get();
            let ranked = query.order == EvidenceOrder::Relevance;
            let pins = if ranked {
                &query.pins
            } else {
                &query.pins[query.offset..query.next_offset().unwrap_or(query.pins.len())]
            };
            let mut candidates = Vec::new();
            for pin in pins {
                // A missing or unreviewed pin contributes no data, count or deadline to another match.
                if reader
                    .grant
                    .as_ref()
                    .and_then(|g| g.disclosure.as_ref())
                    .is_some_and(|d| !d.records.contains(pin))
                {
                    continue;
                }
                reader.valid_until.set(grant_deadline);
                let Some(row) = reader.read(&query.read(pin), &mut 0, 0)? else {
                    continue;
                };
                if let Some(strength) = query.match_strength(&row) {
                    // At most 16 candidates. Insert behind equal scores to preserve pin order.
                    let pos = candidates.partition_point(|(prior, _, _)| *prior >= strength);
                    candidates.insert(pos, (strength, reader.valid_until.get(), row));
                }
            }
            let skip = if ranked {
                let at = clock();
                candidates.retain(|(_, deadline, _)| at < *deadline);
                query.offset
            } else {
                0
            };
            let mut delivery_deadline = grant_deadline;
            for (position, (_, deadline, row)) in
                candidates.into_iter().take(skip + PAGE_PINS).enumerate()
            {
                // Earlier results also determine which rows belong to this ranked page.
                delivery_deadline = delivery_deadline.min(deadline);
                if position >= skip {
                    page.rows.push(row);
                }
            }
            let wire = encode(&page)?;
            if wire.len() > MAX_PAGE_BYTES || !safe(&wire, check)? || clock() >= delivery_deadline {
                return Ok(None);
            }
            if reader.run.is_some() && feedback::installed(db).unwrap_or(false) {
                let elapsed_ms = started.elapsed().as_millis().min(86_400_000) as u64;
                if db.exec_batch("SAVEPOINT field_feedback_observe").is_ok() {
                    if feedback::observe(&reader, query, &page, delivery_deadline, elapsed_ms)
                        .is_err()
                    {
                        db.exec_batch("ROLLBACK TO field_feedback_observe")?;
                        // Feedback storage may be unavailable while the actual read is healthy.
                        // Only existing rows are marked, without creating a new enrollment.
                        let _ = db.execute_cached("UPDATE _field_feedback_policy SET observer_failed=1 WHERE project=?1 AND observer_failed=0", &[reader.project.into()]);
                        let _ = feedback::invalidate(db,reader.project,reader.run.unwrap_or_default());
                    }
                    db.exec_batch("RELEASE field_feedback_observe")?;
                }
                if clock() >= delivery_deadline {
                    // Never count a result that the host refused at the handoff.
                    return Err(EXPIRED.into());
                }
            }
            Ok(Some(page))
        })
        .or_else(|err| if err == EXPIRED { Ok(None) } else { Err(err) })
    }
}
