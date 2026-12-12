// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::field_evidence::{EvidencePage, EvidenceSearch, MAX_PAGE_BYTES, PAGE_PINS};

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
            let mut delivery_deadline = grant_deadline;
            for pin in query.pins.iter().skip(query.offset).take(PAGE_PINS) {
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
                if query.matches(&row) {
                    delivery_deadline = delivery_deadline.min(reader.valid_until.get());
                    page.rows.push(row);
                }
            }
            let wire = encode(&page)?;
            if wire.len() > MAX_PAGE_BYTES || !safe(&wire, check)? || clock() >= delivery_deadline {
                return Ok(None);
            }
            Ok(Some(page))
        })
    }
}
