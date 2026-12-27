// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Suggest current decisions from the question. Keep literal find independent.

use super::{FieldPage, SqliteConn, one};

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

// [field.project] Keep a small mask per candidate so document frequency can
// weight each word once, regardless of repetition. Load the winning records
// from the same snapshot. A concurrent replacement must not mix revisions.
pub(super) fn suggestions(
    db: &SqliteConn,
    project: &str,
    question: &str,
    file: Option<&str>,
    at: u64,
) -> Result<FieldPage, String> {
    let question = question.to_lowercase();
    const COMMON: &str = "a an and are as at be by can do does for from how i if in is it of on or \
                          should that the this to we what when where which will with would you";
    let mut terms: Vec<_> = words(&question)
        .filter(|word| !COMMON.split_ascii_whitespace().any(|w| w == *word))
        .collect();
    terms.sort_unstable();
    terms.dedup();
    if terms.len() > u64::BITS as usize {
        return Err("Use up to 64 different words in a Field question.".into());
    }
    if terms.is_empty() {
        return Ok(FieldPage {
            entries: Vec::new(),
            more: false,
            sources: Default::default(),
            request_impact: Vec::new(),
        });
    }
    let mut hits = Vec::new();
    let mut frequency = [0u64; u64::BITS as usize];
    let mut count = 0u64;
    // Walk the partial index of current decisions or the exact file index.
    // The optional file predicate would otherwise scan the project's notes.
    let mut last_topic = String::new();
    let mut last_id = 0u64;
    loop {
        let rows = if let Some(file) = file {
            db.query(
                "SELECT id,topic,body FROM field_entries INDEXED BY field_file
                 WHERE project=?1 AND file=?2 AND kind='decision' AND ended IS NULL
                 AND id>?3 ORDER BY id LIMIT 256",
                &[project.into(), file.into(), last_id.into()],
            )?
        } else {
            db.query(
                "SELECT id,topic,body FROM field_entries INDEXED BY field_decision
                 WHERE project=?1 AND kind='decision' AND ended IS NULL
                 AND topic>?2 ORDER BY topic LIMIT 256",
                &[project.into(), last_topic.as_str().into()],
            )?
        };
        for row in &rows {
            count += 1;
            last_id = row.get_u64(0);
            let body = row.text(2).to_lowercase();
            let mut mask = 0u64;
            for word in words(row.text(1)).chain(words(&body)) {
                if let Ok(i) = terms.binary_search(&word) {
                    let bit = 1 << i;
                    if mask & bit == 0 {
                        mask |= bit;
                        frequency[i] += 1;
                    }
                }
            }
            if mask.count_ones() as usize >= terms.len().min(2) {
                let exact = row.text(1) == question
                    || body == question
                    || body
                        .split_once('?')
                        .is_some_and(|(title, _)| title == question.trim_end_matches('?'));
                hits.push((last_id, mask, exact));
            }
        }
        if rows.len() < 256 {
            break;
        }
        last_topic = rows[255].get_string(1);
    }
    // A term in half as many decisions contributes one extra point.
    let mut best = [(false, 0u32, 0u64); 3];
    for (id, mut mask, exact) in hits {
        let mut score = 0;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            score += 1 + (count / frequency[index]).ilog2();
            mask &= mask - 1;
        }
        if (exact, score, id) > best[2] {
            best[2] = (exact, score, id);
            best.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    let mut entries = Vec::new();
    for (_, _, id) in best {
        if id != 0 {
            entries.push(one(db, project, id, at)?);
        }
    }
    Ok(FieldPage {
        request_impact: super::request_impact(
            db,
            project,
            &entries
                .iter()
                .map(|e| e.draft.topic.as_str())
                .collect::<Vec<_>>(),
        )?,
        entries,
        more: false,
        sources: Default::default(),
    })
}
