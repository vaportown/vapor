// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Suggest current decisions from the question. Keep literal find independent.

use super::{FieldPage, SqliteConn, one};
use std::{
    cmp::Reverse,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};
use vapor_proto::field::{Match, MatchReason};

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

// [field.project] Check the same boundaries for a decision and a quoted
// note. Try every start so a rejected occurrence cannot hide an overlapping
// match. Keep literal matching for scripts that do not separate words.
fn contains_phrase(text: &str, phrase: &str) -> bool {
    if !phrase.is_ascii() {
        return text.contains(phrase);
    }
    let Some(first) = phrase.chars().next() else {
        return false;
    };
    let right = phrase.ends_with(char::is_alphanumeric);
    text.match_indices(first).any(|(i, _)| {
        let (before, rest) = text.split_at(i);
        (!first.is_alphanumeric() || !before.ends_with(char::is_alphanumeric))
            && rest
                .strip_prefix(phrase)
                .is_some_and(|after| !right || !after.starts_with(char::is_alphanumeric))
    })
}

// [field.project] Keep a small mask per candidate so document frequency can
// weight each word once, regardless of repetition. Load the winning records
// from the same snapshot. A concurrent replacement must not mix revisions.
pub(super) fn suggestions(
    db: &SqliteConn,
    project: &str,
    question: &str,
    file: Option<&str>,
    related: bool,
    at: u64,
) -> Result<FieldPage, String> {
    let path = question;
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
    // [field.project] A question can mention the right subject but ask
    // about an unrelated detail. Keep the same threshold without a final
    // question mark. Match a whole word so topics like "where.clause"
    // and paths like "is/ready" remain keyword searches.
    const OPENERS: &str = "am are can could did do does has have how is may must should was were \
                           what when where which who whose why will would";
    let asking = question.ends_with(['?', '？'])
        || question
            .split_whitespace()
            .next()
            .is_some_and(|first| OPENERS.split_ascii_whitespace().any(|w| w == first));
    let minimum = if asking {
        terms.len() / 2 + 1
    } else {
        terms.len().min(2)
    };
    let mut copies = HashMap::<u64, u64>::new();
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
                "SELECT id,topic,body,file FROM field_entries INDEXED BY field_current_file
                 WHERE project=?1 AND file=?2 AND kind='decision' AND ended IS NULL
                 AND id>?3 ORDER BY id LIMIT 256",
                &[project.into(), file.into(), last_id.into()],
            )?
        } else {
            db.query(
                "SELECT id,topic,body,file FROM field_entries INDEXED BY field_decision
                 WHERE project=?1 AND kind='decision' AND ended IS NULL
                 AND topic>?2 ORDER BY topic LIMIT 256",
                &[project.into(), last_topic.as_str().into()],
            )?
        };
        for row in &rows {
            count += 1;
            last_id = row.get_u64(0);
            let body = row.text(2).to_lowercase();
            let title = body.split_once(['?', '？']).map(|(title, _)| title);
            let direct = row.text(1) == question || row.text(3) == path;
            let verbatim = body == question
                || title
                    .is_some_and(|s| !s.is_empty() && s == question.trim_end_matches(['?', '？']));
            // A path, topic, complete decision, or question can consist
            // entirely of common words. Never infer a match from zero terms.
            if terms.is_empty() && !direct && !verbatim {
                continue;
            }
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
            let matched = mask.count_ones() as usize;
            let literal = (matched == terms.len() || !question.is_ascii())
                && contains_phrase(&body, &question);
            if !direct && !verbatim && !literal && matched < minimum {
                continue;
            }
            let priority = if direct {
                4
            } else if verbatim {
                3
            } else if matched == terms.len()
                && title
                    .is_some_and(|s| terms.iter().all(|term| words(s).any(|word| word == *term)))
            {
                2
            } else if literal {
                1
            } else {
                0
            };
            // Group repeated examples when ranking suggestions. Keep case
            // differences in paths and identifiers. Find returns every copy.
            let mut hasher = DefaultHasher::new();
            row.text(2).hash(&mut hasher);
            let body_key = hasher.finish();
            *copies.entry(body_key).or_default() += 1;
            hits.push((last_id, mask, priority, body_key));
        }
        if rows.len() < 256 {
            break;
        }
        last_topic = rows[255].get_string(1);
    }
    // A term in half as many decisions contributes one extra point.
    let mut best = [(0u8, 0u32, Reverse(u64::MAX), 0u64, 0u32, 0u64); 3];
    for (id, mut mask, priority, body_key) in hits {
        let matched = mask.count_ones();
        let mut score = 0;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            score += 1 + (count / frequency[index]).ilog2();
            mask &= mask - 1;
        }
        let candidate = (
            priority,
            score,
            Reverse(copies[&body_key]),
            id,
            matched,
            body_key,
        );
        // Keep the best match for each text. An exact topic, for example,
        // beats a more recent copy on another topic.
        let slot = best
            .iter()
            .position(|r| r.3 != 0 && r.5 == body_key)
            .unwrap_or(2);
        if candidate > best[slot] {
            best[slot] = candidate;
            best.sort_unstable_by(|a, b| b.cmp(a));
        }
    }
    let mut entries = Vec::new();
    let mut matches = Vec::new();
    for (priority, _, _, id, matched_words, _) in best {
        if id != 0 {
            entries.push(one(db, project, id, at)?);
            let reason = match priority {
                1 | 3 | 4 => MatchReason::Exact,
                2 => MatchReason::Title,
                _ => MatchReason::Words,
            };
            matches.push(Match {
                id,
                reason,
                matched_words,
            });
        }
    }
    if related
        && terms.len() >= 2
        && matches
            .iter()
            .all(|m| m.reason == MatchReason::Words && (m.matched_words as usize) < terms.len())
        && let Some(id) = related_decision(db, project, file, path)?
    {
        let rule = one(db, project, id, at)?;
        if let Some(pos) = entries.iter().position(|e| e.draft.text == rule.draft.text) {
            entries.remove(pos);
            matches.remove(pos);
        }
        entries.truncate(2);
        matches.truncate(2);
        entries.insert(0, rule);
        matches.insert(
            0,
            Match {
                id,
                reason: MatchReason::RelatedNote,
                matched_words: terms.len() as u32,
            },
        );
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
        matches,
        more: false,
        sources: Default::default(),
    })
}

// [field.project] A literal quote in notes can help the reader find a rule
// whose wording has changed. Ambiguous topics yield no suggestion.
fn related_decision(
    db: &SqliteConn,
    project: &str,
    file: Option<&str>,
    phrase: &str,
) -> Result<Option<u64>, String> {
    // Seek by id in chunks. After the first match, skip the rest of its
    // topic. One match elsewhere is enough to make the phrase ambiguous.
    let folded = phrase.to_lowercase();
    let mut topic = None::<String>;
    let mut last = i64::MAX as u64;
    let scope = if file.is_some() { " AND file=?5" } else { "" };
    let ascii = if folded.is_ascii() {
        " AND instr(lower(body),?4)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id,topic,body FROM field_entries
        WHERE project=?1 AND id<=?2 AND (?3 IS NULL OR topic<>?3)
        AND (kind='work')=0 AND kind='note'{scope}{ascii}
        ORDER BY id DESC LIMIT 128"
    );
    loop {
        let mut args = vec![project.into(), last.into(), topic.clone().into()];
        if folded.is_ascii() || file.is_some() {
            args.push(folded.as_str().into());
        }
        if let Some(file) = file {
            args.push(file.into());
        }
        let rows = db.query_cached(&sql, &args)?;
        for row in &rows {
            last = row.get_u64(0).saturating_sub(1);
            if !contains_phrase(&row.text(2).to_lowercase(), &folded) {
                continue;
            }
            match &topic {
                None => topic = Some(row.get_string(1)),
                Some(t) if t != row.text(1) => return Ok(None),
                _ => {}
            }
        }
        if rows.len() < 128 || last == 0 {
            break;
        }
    }
    let Some(topic) = topic else {
        return Ok(None);
    };
    let rows = db.query_cached(
        "SELECT id FROM field_entries WHERE project=?1 AND topic=?2 AND kind='decision'
         AND ended IS NULL AND (?3 IS NULL OR file=?3)",
        &[project.into(), topic.into(), file.map(str::to_owned).into()],
    )?;
    Ok(rows.first().map(|row| row.get_u64(0)))
}
