// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Explicit local searches only. Passage vectors live for one request. A partial
//! corpus or a missing local helper falls back to the scoped lexical search.

use crate::{blocking, state::DaemonState, workspace_http::embed_texts};
use std::{collections::HashSet, time::Duration};
use vapor_search::{history::vectors::BATCH, vector::two_pass};
use vapor_store::reading::{Filter, Hit, Scope};

type Embedding = ([i8; 256], [u8; 32]);

fn document(row: &Hit) -> Option<String> {
    let mut text = row.item.title.clone();
    for field in row.headings.iter().chain([&row.item.summary, &row.excerpt]) {
        if !field.trim().is_empty() {
            text.push('\n');
            text.push_str(field);
        }
    }
    (text.len() <= 8192).then_some(text)
}

fn rank(
    filter: &Filter,
    rows: &[Hit],
    query: &Embedding,
    vectors: &[Embedding],
) -> Option<Vec<Hit>> {
    if rows.len() != vectors.len() {
        return None;
    }
    let candidates = rows
        .iter()
        .zip(vectors)
        .map(|(row, (vector, bits))| (row.item.id.as_str(), vector, bits))
        .collect::<Vec<_>>();
    let order = two_pass(&candidates, &query.0, &query.1, candidates.len());
    let mut seen = HashSet::new();
    Some(
        order
            .into_iter()
            .map(|(i, _)| &rows[i])
            .filter(|row| seen.insert(row.item.id.as_str()))
            .skip(filter.offset)
            .take(filter.limit)
            .map(|row| {
                let mut hit = row.clone();
                hit.excerpt = hit
                    .excerpt
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(240)
                    .collect();
                hit
            })
            .collect(),
    )
}

async fn snapshot(
    state: &DaemonState,
    scope: &Scope,
    filter: &Filter,
) -> Result<Option<Vec<Hit>>, String> {
    let db = state.vapor_store().map_err(|_| "storage")?;
    let scope = scope.clone();
    let filter = filter.clone();
    blocking::run(move || db.personal_reading_passages(&scope, &filter))
        .await
        .map_err(|_| "storage")?
}

// spec[impl search.vector.local] spec[impl search.vector.out-of-daemon]
async fn infer(state: &DaemonState, filter: &Filter, rows: &[Hit]) -> Option<Vec<Hit>> {
    if !blocking::run(vapor_os::embedding_power::may_query)
        .await
        .ok()?
    {
        return None;
    }
    // Use only the installed model. The local ML socket verifies its manifest
    // and generation. There is no install or external inference path here.
    let documents = rows.iter().map(document).collect::<Option<Vec<_>>>()?;
    let question = state.checked_name_text(filter.q.clone()).await.ok()?;
    if question != filter.q {
        return None;
    }
    let query = embed_texts(state, &[question], "query", true)
        .await?
        .pop()?;
    let mut vectors = Vec::with_capacity(documents.len());
    for batch in documents.chunks(BATCH) {
        for text in batch {
            if state.checked_name_text(text.clone()).await.ok()?.as_str() != text {
                return None;
            }
        }
        let items = embed_texts(state, batch, "document", true).await?;
        if items.len() != batch.len() {
            return None;
        }
        vectors.extend(items);
    }
    rank(filter, rows, &query, &vectors)
}

// spec[impl library.reader.search] spec[impl search.vector.optional]
pub(super) async fn search(
    state: &DaemonState,
    scope: &Scope,
    filter: Filter,
) -> Result<Option<Vec<Hit>>, String> {
    static INFERENCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let Ok(_permit) = INFERENCE.try_acquire() else {
        return Ok(None);
    };
    if filter.q.trim().is_empty() {
        return Ok(None);
    }
    let Some(rows) = snapshot(state, scope, &filter).await? else {
        return Ok(None);
    };
    if rows.is_empty() {
        return Ok(None);
    }
    // Reserve time for the lexical fallback and delivery within the local
    // client's five-second I/O deadline, including a cold model start.
    let Ok(Some(hits)) =
        tokio::time::timeout(Duration::from_millis(3500), infer(state, &filter, &rows)).await
    else {
        return Ok(None);
    };
    if snapshot(state, scope, &filter).await?.as_ref() != Some(&rows) {
        return Err("changed".into());
    }
    Ok(Some(hits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_store::{VaporStore, reading::Save};

    #[test]
    // spec[verify library.reader.search]
    fn local_ranking_keeps_one_matching_page_and_rejects_incomplete_results() {
        let scope = Scope {
            host: "host".into(),
            kind: "session".into(),
            id: "id".into(),
        };
        let store = VaporStore::open_in_memory("test-device").unwrap();
        let save = Save {
            url: "https://example.org/book.pdf".into(),
            title: "Book".into(),
            markdown: "# First\n\nNear.\u{c}# Second\n\nBest.".into(),
            ..Default::default()
        };
        store.reading_save(&scope, &save, None, 1).unwrap();
        let filter = Filter {
            q: "example".into(),
            ..Filter::default()
        };
        let mut rows = store
            .personal_reading_passages(&scope, &filter)
            .unwrap()
            .unwrap();
        let mut query = ([0_i8; 256], [0_u8; 32]);
        query.0[1] = 2;
        let mut near = query;
        near.0[2] = 1;
        assert!(rank(&filter, &rows, &query, &[near]).is_none());
        let hits = rank(&filter, &rows, &query, &[near, query]).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page, Some(2));
        assert_eq!(hits[0].headings, ["Second"]);
        assert_eq!(document(&rows[1]).unwrap(), "Book\nSecond\nBest.");
        rows[1].excerpt = "x".repeat(8193);
        assert!(document(&rows[1]).is_none());
    }
}
