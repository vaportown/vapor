// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `GET /v1/forum/search`, served from `search.db` with the bytes it always returned:
//! the same documents, the same FTS5 table shape, the same vectors, and `ranking.v0`.
use vapor_proto::HybridSearchHit;
use vapor_store::VaporStore;
use vapor_store::embed_text_256d;
use vapor_store::sqlite_ffi::SqlVal;

use crate::ranking::RANKING_V0;
use crate::vector::{IndexedDoc, fuse_two_pass_and_fts};
use crate::{SearchError, SearchIndex};

/// The model of the local embedding service's vectors.
pub const SERVICE_MODEL: &str = "embeddinggemma-2";
/// The model of the feature-hashed vectors `vapor.db` writes until the service replaces them.
pub const HASH_MODEL: &str = "vapor-hash-256d-v1";

pub(crate) fn match_expression(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .take(12)
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

/// The query as the route ranks it: the text, its vectors, and their model. `None`
/// when it ranks nothing.
fn prepared<'a>(
    query: &'a str,
    embedding: Option<(&[i8; 256], &[u8; 32])>,
    limit: usize,
) -> Option<(&'a str, [i8; 256], [u8; 32], &'static str)> {
    match embedding {
        Some((v, b)) => Some((query, *v, *b, SERVICE_MODEL)),
        None => {
            let trimmed = query.trim();
            if trimmed.is_empty() || limit == 0 {
                return None;
            }
            let (v, b) = embed_text_256d(trimmed);
            Some((trimmed, v, b, HASH_MODEL))
        }
    }
}

/// A candidate with a 256-dimension vector; others are skipped, as before.
#[allow(clippy::too_many_arguments)]
fn candidate(
    doc_id: String,
    kind: String,
    project: String,
    title: String,
    body: String,
    kept: bool,
    int8: Vec<u8>,
    bits: Vec<u8>,
    in_model: bool,
) -> Option<IndexedDoc> {
    let (Ok(vec_int8), Ok(vec_bits)) = (<[u8; 256]>::try_from(int8), <[u8; 32]>::try_from(bits))
    else {
        return None;
    };
    Some(IndexedDoc {
        doc_id,
        kind,
        project,
        title,
        body,
        is_kept_decision: kept,
        query_space: in_model,
        vec_int8: vec_int8.map(|b| b as i8),
        vec_bits,
    })
}

/// The route's answer read from `vapor.db` with the statements it used before
/// `search.db`, for when the index is not current. Same ranking, same bytes.
// spec[impl search.cli.old-form]
pub(crate) fn forum_search_in_store(
    store: &VaporStore,
    project: Option<&str>,
    query: &str,
    embedding: Option<(&[i8; 256], &[u8; 32])>,
    limit: usize,
) -> Result<Vec<HybridSearchHit>, SearchError> {
    let Some((query, q_int8, q_bits, model)) = prepared(query, embedding, limit) else {
        return Ok(Vec::new());
    };
    let expr = match_expression(query);
    let (rows, fts_ids) = store
        .search_documents_in_store(project, expr.as_deref(), RANKING_V0.lexical_pool(limit))
        .map_err(SearchError::Store)?;
    let docs: Vec<IndexedDoc> = rows
        .into_iter()
        .filter_map(|d| {
            let in_model = d.model_id == model;
            candidate(
                d.doc_id, d.kind, d.project, d.title, d.body, d.kept, d.vec_int8, d.vec_bits,
                in_model,
            )
        })
        .collect();
    Ok(fuse_two_pass_and_fts(
        &docs,
        &fts_ids,
        &q_int8,
        &q_bits,
        limit,
        &RANKING_V0,
    ))
}

impl SearchIndex {
    /// Ranks the legacy documents for `query`: by the service's vector when the caller
    /// has one, otherwise by the hash vector of the trimmed query, which scores only
    /// documents still holding hash vectors.
    // spec[impl search.cli.old-form]
    pub fn forum_search(
        &self,
        project: Option<&str>,
        query: &str,
        embedding: Option<(&[i8; 256], &[u8; 32])>,
        limit: usize,
    ) -> Result<Vec<HybridSearchHit>, SearchError> {
        let Some((query, q_int8, q_bits, model)) = prepared(query, embedding, limit) else {
            return Ok(Vec::new());
        };
        let project = project.filter(|p| !p.trim().is_empty());
        let rows = self.conn.query(
            "SELECT d.source, d.source_kind, d.project, d.title, d.text, d.kept, v.i8, v.bits, v.model
             FROM docs d JOIN vecs v ON v.doc = d.id
             WHERE d.source IS NOT NULL AND (?1 IS NULL OR d.project = ?1)",
            &[project.map(SqlVal::from).unwrap_or(SqlVal::Null)],
        ).map_err(SearchError::from_index)?;
        let docs: Vec<IndexedDoc> = rows
            .into_iter()
            .filter_map(|row| {
                candidate(
                    row.get_string(0),
                    row.get_string(1),
                    row.get_string(2),
                    row.get_string(3),
                    row.get_string(4),
                    row.get_i64(5) != 0,
                    row.get_blob(6),
                    row.get_blob(7),
                    row.get_string(8) == model,
                )
            })
            .collect();
        let mut fts_ids = Vec::new();
        if self.features.legacy
            && let Some(expr) = match_expression(query)
        {
            let pool = RANKING_V0.lexical_pool(limit) as i64;
            let rows = match project {
                Some(project) => self.conn.query(
                    "SELECT doc_id FROM legacy_fts WHERE legacy_fts MATCH ?1 AND project = ?2
                     ORDER BY bm25(legacy_fts) LIMIT ?3",
                    &[expr.into(), project.into(), pool.into()],
                ),
                None => self.conn.query(
                    "SELECT doc_id FROM legacy_fts WHERE legacy_fts MATCH ?1
                     ORDER BY bm25(legacy_fts) LIMIT ?2",
                    &[expr.into(), pool.into()],
                ),
            };
            // A query FTS5 cannot parse matches nothing, as before; corruption still
            // reaches the caller.
            let rows = match rows.map_err(SearchError::from_index) {
                Ok(rows) => rows,
                Err(SearchError::Index(_)) => Vec::new(),
                Err(err) => return Err(err),
            };
            fts_ids.extend(rows.iter().map(|r| r.get_string(0)));
        }
        Ok(fuse_two_pass_and_fts(
            &docs,
            &fts_ids,
            &q_int8,
            &q_bits,
            limit,
            &RANKING_V0,
        ))
    }
}
