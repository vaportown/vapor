// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `SearchQuery` to `SearchPage`: up to three ranked lists (words and identifier
//! substrings, exact facts, vectors) over the documents the filters allow, fused by
//! reciprocal rank with the priors of `ranking.v1`.
use std::collections::{BTreeMap, HashMap};

use vapor_proto::search::{
    ContentCoverage, DataClass, DocKind, HitScore, Retriever, RetrieverRanks, SEARCH_WIRE_VERSION,
    SearchCoverage, SearchHit, SearchPage, SearchQuery, VectorCoverage,
};
use vapor_store::sqlite_ffi::SqlVal;

use crate::ranking::{RANKING_V1, Ranking};
use crate::source::query_kind;
use crate::vector::{cosine_similarity_int8, rank_candidates};
use crate::{SearchError, SearchIndex};

/// A query embedding and the model that made it.
#[derive(Debug, Clone, Copy)]
pub struct QueryVector<'a> {
    pub model: &'a str,
    pub int8: &'a [i8; 256],
    pub bits: &'a [u8; 32],
}

/// The most hits one page returns.
pub const MAX_LIMIT: u32 = 100;

pub(crate) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .take(16)
        .map(str::to_owned)
        .collect()
}

/// Whitespace-separated pieces that may be facts or identifiers: kept whole.
pub(crate) fn pieces(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|p| p.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == ';'))
        .filter(|p| p.chars().count() >= 3)
        .take(16)
        .map(str::to_owned)
        .collect()
}

/// Whether a piece reads as an identifier, a path, a reference, or an error code
/// rather than a word: only those reach the substring index and the fact list, unless
/// words alone found too little.
pub(crate) fn code_like(piece: &str) -> bool {
    piece.chars().any(|c| !c.is_alphabetic())
        || piece
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

pub(crate) fn quoted(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}

fn mark(params: &mut Vec<SqlVal>, value: SqlVal) -> String {
    params.push(value);
    format!("?{}", params.len())
}

fn one_of(params: &mut Vec<SqlVal>, values: impl IntoIterator<Item = String>) -> String {
    values
        .into_iter()
        .map(|v| mark(params, v.into()))
        .collect::<Vec<_>>()
        .join(",")
}

/// `WHERE` terms over `d` (docs) for the query's kinds, class, and filters.
fn filter_sql(query: &SearchQuery) -> (String, Vec<SqlVal>) {
    let filters = &query.filters;
    let mut p: Vec<SqlVal> = Vec::new();
    let kinds: Vec<DocKind> = if filters.kind.is_empty() {
        DocKind::ALL.to_vec()
    } else {
        filters.kind.clone()
    };
    let mut sql = format!(
        "d.kind IN ({})",
        one_of(&mut p, kinds.iter().map(|k| k.as_str().to_owned()))
    );
    let classes = [
        DataClass::Facts,
        DataClass::Derived,
        DataClass::Content,
        DataClass::Forum,
    ]
    .into_iter()
    .filter(|c| c.within(query.class))
    .map(|c| c.as_str().to_owned());
    sql += &format!(" AND d.class IN ({})", one_of(&mut p, classes));
    if !filters.project.is_empty() {
        sql += &format!(
            " AND d.project IN ({})",
            one_of(&mut p, filters.project.clone())
        );
    }
    if !filters.host.is_empty() {
        sql += &format!(" AND d.host IN ({})", one_of(&mut p, filters.host.clone()));
    }
    if let Some(since) = filters.since_ms {
        sql += &format!(" AND d.at_ms >= {}", mark(&mut p, since.into()));
    }
    if let Some(until) = filters.until_ms {
        sql += &format!(" AND d.at_ms <= {}", mark(&mut p, until.into()));
    }
    for (key, values) in [
        ("author", &filters.author),
        ("state", &filters.state),
        ("forge", &filters.forge),
        ("model", &filters.model),
        ("error", &filters.error),
    ] {
        if values.is_empty() {
            continue;
        }
        let key = mark(&mut p, key.into());
        let values = one_of(&mut p, values.clone());
        sql += &format!(
            " AND EXISTS (SELECT 1 FROM facts f WHERE f.doc = d.id AND f.key = {key} AND f.value IN ({values}))"
        );
    }
    if !filters.path.is_empty() {
        let terms: Vec<String> = filters
            .path
            .iter()
            .map(|prefix| {
                let n = mark(&mut p, prefix.clone().into());
                format!("substr(f.value, 1, length({n})) = {n}")
            })
            .collect();
        sql += &format!(
            " AND EXISTS (SELECT 1 FROM facts f WHERE f.doc = d.id AND f.key = 'path' AND ({}))",
            terms.join(" OR ")
        );
    }
    (sql, p)
}

#[derive(Default)]
struct Candidate {
    vector: Option<u32>,
    lexical: Option<u32>,
    why: Vec<String>,
    facts: Option<u32>,
    cosine: Option<f64>,
    bm25: Option<f64>,
}

fn entry(found: &mut HashMap<String, Candidate>, doc: String) -> &mut Candidate {
    found.entry(doc).or_default()
}

impl SearchIndex {
    /// Answers `query` from this device's index. `vector` is the query's embedding,
    /// when the embedding process answered; `now_ms` dates the recency prior; `host`
    /// names this device in `answered_by`.
    // spec[impl search.index.lexical]
    // spec[impl search.query.class-and-partial]
    // spec[impl search.query.mergeable]
    // spec[impl search.rank.fused]
    pub fn query(
        &self,
        query: &SearchQuery,
        vector: Option<QueryVector<'_>>,
        now_ms: u64,
        host: &str,
    ) -> Result<SearchPage, SearchError> {
        self.query_scoped(query, vector, now_ms, host, false)
    }

    /// Filter before ranking. Questions and decisions share the Post document
    /// kind but do not have a thread cursor, so cannot displace readable hits.
    pub fn forum_posts(
        &self,
        query: &SearchQuery,
        vector: Option<QueryVector<'_>>,
        now_ms: u64,
        host: &str,
    ) -> Result<SearchPage, SearchError> {
        self.query_scoped(query, vector, now_ms, host, true)
    }

    fn query_scoped(
        &self,
        query: &SearchQuery,
        vector: Option<QueryVector<'_>>,
        now_ms: u64,
        host: &str,
        posts_only: bool,
    ) -> Result<SearchPage, SearchError> {
        let invalid = |m: String| Err(SearchError::Invalid(m));
        if query.v != SEARCH_WIRE_VERSION {
            return invalid(format!("unsupported search query version {}", query.v));
        }
        if !(1..=MAX_LIMIT).contains(&query.limit) {
            return invalid(format!("limit must be between 1 and {MAX_LIMIT}"));
        }
        if query.filters.kind.contains(&DocKind::Unknown) {
            return invalid("a kind filter names a kind this version does not know".into());
        }
        let offset: usize = match &query.cursor {
            None => 0,
            Some(cursor) => match cursor.parse() {
                Ok(offset) => offset,
                Err(_) => return invalid("invalid search cursor".into()),
            },
        };
        let sql = |sql: &str, params: &[SqlVal]| {
            self.conn
                .query(sql, params)
                .map_err(SearchError::from_index)
        };
        let ranking: &Ranking = &RANKING_V1;
        let limit = query.limit as usize;
        // A negative SQLite LIMIT would remove the bound on the retriever.
        let Some(want) = offset.checked_add(limit) else {
            return invalid("invalid search cursor".into());
        };
        let Ok(lexical_pool) = i64::try_from(ranking.lexical_pool(want)) else {
            return invalid("invalid search cursor".into());
        };
        let (mut filter, params) = filter_sql(query);
        if posts_only {
            filter += " AND d.source_kind = 'forum_post'";
        }
        let with = |extra: &[SqlVal]| -> Vec<SqlVal> {
            let mut all = params.clone();
            all.extend_from_slice(extra);
            all
        };
        let next_mark = |n: usize| format!("?{}", params.len() + n);
        let uses = |r: Retriever| query.retrievers.contains(&r);
        let mut found: HashMap<String, Candidate> = HashMap::new();
        let mut partial = false;

        // Words in title, text, and identifiers; then identifier substrings.
        let words = words(&query.text);
        if uses(Retriever::Lexical) && !words.is_empty() {
            if self.features.lexical {
                let expr = words
                    .iter()
                    .map(|w| format!("{}*", quoted(w)))
                    .collect::<Vec<_>>()
                    .join(" OR ");
                let [wt, wx, wi] = ranking.bm25_weights;
                let rows = sql(
                    &format!(
                        "SELECT d.doc, bm25(fts, {wt}, {wx}, {wi}) AS score FROM fts JOIN docs d ON d.id = fts.rowid
                         WHERE fts MATCH {} AND {filter} ORDER BY score, d.doc LIMIT {}",
                        next_mark(1),
                        next_mark(2)
                    ),
                    &with(&[expr.into(), lexical_pool.into()]),
                )?;
                let mut rank = 0u32;
                for row in rows {
                    rank += 1;
                    let c = entry(&mut found, row.get_string(0));
                    c.lexical = Some(rank);
                    c.bm25 = match row.0.get(1) {
                        Some(SqlVal::Real(v)) => Some(*v),
                        _ => None,
                    };
                    c.why.push("text".into());
                }
                let few = (rank as usize) < want;
                let substrings: Vec<String> = pieces(&query.text)
                    .into_iter()
                    .filter(|p| few || code_like(p))
                    .collect();
                if self.features.trigram && !substrings.is_empty() {
                    let expr = substrings
                        .iter()
                        .map(|p| quoted(p))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let rows = sql(
                        &format!(
                            "SELECT d.doc FROM idfts JOIN docs d ON d.id = idfts.rowid
                             WHERE idfts MATCH {} AND {filter} ORDER BY bm25(idfts), d.doc LIMIT {}",
                            next_mark(1),
                            next_mark(2)
                        ),
                        &with(&[expr.into(), lexical_pool.into()]),
                    )?;
                    for row in rows {
                        let c = entry(&mut found, row.get_string(0));
                        if c.lexical.is_none() {
                            rank += 1;
                            c.lexical = Some(rank);
                        }
                        c.why.push("ident".into());
                    }
                }
            } else {
                partial = true;
            }
        }

        // Exact facts named in the text, newest first.
        let pieces: Vec<String> = pieces(&query.text)
            .into_iter()
            .filter(|p| code_like(p))
            .collect();
        if uses(Retriever::Facts) && !pieces.is_empty() {
            let marks: Vec<String> = (0..pieces.len()).map(|i| next_mark(i + 1)).collect();
            let mut extra: Vec<SqlVal> = pieces.iter().map(|p| p.clone().into()).collect();
            extra.push(lexical_pool.into());
            let rows = sql(
                &format!(
                    "SELECT d.doc, MIN(f.key) FROM facts f JOIN docs d ON d.id = f.doc
                     WHERE f.key IN ('forge', 'path', 'link', 'error', 'secondary') AND f.value IN ({}) AND {filter}
                     GROUP BY d.doc ORDER BY d.at_ms DESC, d.doc LIMIT {}",
                    marks.join(","),
                    next_mark(pieces.len() + 1)
                ),
                &with(&extra),
            )?;
            for (rank, row) in rows.iter().enumerate() {
                let c = entry(&mut found, row.get_string(0));
                c.facts = Some(rank as u32 + 1);
                c.why.push(format!("fact:{}", row.get_string(1)));
            }
        }

        // Vectors, only with a query embedding.
        let mut coverage_vector = VectorCoverage::None;
        if uses(Retriever::Vector) {
            match vector {
                Some(v) => {
                    coverage_vector = VectorCoverage::Used;
                    let rows = sql(
                        &format!(
                            "SELECT d.doc, v.i8, v.bits FROM vecs v JOIN docs d ON d.id = v.doc
                             WHERE v.model = {} AND {filter}",
                            next_mark(1)
                        ),
                        &with(&[v.model.into()]),
                    )?;
                    // Borrow both blobs. Decode signed bytes only for the Hamming survivors.
                    let candidates: Vec<(&str, &[u8; 256], &[u8; 32])> = rows
                        .iter()
                        .filter_map(|row| {
                            let [doc, bytes, bits] = row.0.as_slice() else {
                                return None;
                            };
                            Some((
                                doc.as_str()?,
                                bytes.as_blob()?.try_into().ok()?,
                                bits.as_blob()?.try_into().ok()?,
                            ))
                        })
                        .collect();
                    let ranked =
                        rank_candidates(&candidates, v.bits, ranking.vector_pool(want), |bytes| {
                            cosine_similarity_int8(v.int8, &bytes.map(u8::cast_signed))
                        });
                    for (rank, (idx, cosine)) in ranked.into_iter().enumerate() {
                        let c = entry(&mut found, candidates[idx].0.to_owned());
                        c.vector = Some(rank as u32 + 1);
                        c.cosine = Some(cosine);
                        c.why.push("vector".into());
                    }
                }
                None => partial = true,
            }
        }

        // The project of `near`, for the own-project prior.
        let near_project = match &query.near {
            Some(near) => sql(
                "SELECT project FROM docs WHERE substr(doc, 1, length(?1) + 1) = ?1 || '@' LIMIT 1",
                &[near.as_str().into()],
            )?
            .first()
            .map(|row| row.get_string(0)),
            None => None,
        };

        // Fuse, with priors.
        let docs: Vec<String> = found.keys().cloned().collect();
        let mut rows: HashMap<String, vapor_store::sqlite_ffi::SqlRow> = HashMap::new();
        for chunk in docs.chunks(200) {
            let marks: Vec<String> = (1..=chunk.len()).map(|i| format!("?{i}")).collect();
            let params: Vec<SqlVal> = chunk.iter().map(|d| d.as_str().into()).collect();
            for row in sql(
                &format!(
                    "SELECT doc, kind, host, class, project, at_ms, title, text, kept FROM docs WHERE doc IN ({})",
                    marks.join(",")
                ),
                &params,
            )? {
                rows.insert(row.get_string(0), row);
            }
        }
        let rrf = |rank: Option<u32>| rank.map_or(0.0, |r| 1.0 / (ranking.rrf_k + f64::from(r)));
        let mut scored: Vec<(f64, String)> = found
            .iter()
            .filter_map(|(doc, c)| {
                let row = rows.get(doc)?;
                let mut score = rrf(c.lexical) + rrf(c.facts) + rrf(c.vector);
                if row.get_i64(8) != 0 {
                    score *= ranking.kept;
                }
                if near_project
                    .as_deref()
                    .is_some_and(|p| !p.is_empty() && p == row.get_string(4))
                {
                    score *= ranking.own_project;
                }
                score *= ranking.recency(now_ms.saturating_sub(row.get_u64(5)));
                Some((score, doc.clone()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let next = (scored.len() > want).then(|| want.to_string());
        let page: Vec<(f64, String)> = scored.into_iter().skip(offset).take(limit).collect();

        let mut hits = Vec::with_capacity(page.len());
        for (fused, doc) in page {
            let row = &rows[&doc];
            let c = &found[&doc];
            let kind = query_kind(&row.get_string(1))
                .ok_or_else(|| SearchError::unusable("a document of an unexpected kind"))?;
            let reference = doc
                .rsplit_once('@')
                .map_or(doc.as_str(), |(r, _)| r)
                .to_owned();
            let mut facts: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for fact in sql(
                "SELECT key, value FROM facts WHERE doc = (SELECT id FROM docs WHERE doc = ?1)
                 ORDER BY key, value",
                &[doc.as_str().into()],
            )? {
                facts
                    .entry(fact.get_string(0))
                    .or_default()
                    .push(fact.get_string(1));
            }
            let project = row.get_string(4);
            let class = match row.get_string(3).as_str() {
                "facts" => DataClass::Facts,
                "derived" => DataClass::Derived,
                "content" => DataClass::Content,
                "forum" => DataClass::Forum,
                _ => DataClass::Unknown,
            };
            let mut why = c.why.clone();
            why.dedup();
            hits.push(SearchHit {
                post: (kind == DocKind::Post)
                    .then(|| reference.trim_start_matches("post/").to_owned()),
                doc: doc.clone(),
                reference,
                kind,
                trail: None,
                turn: None,
                host: row.get_string(2),
                project: (!project.is_empty()).then(|| project.clone()),
                project_name: (!project.is_empty()).then_some(project),
                at_ms: row.get_u64(5),
                title: row.get_string(6),
                line: line(&row.get_string(7)),
                facts,
                more_in_session: 0,
                score: HitScore {
                    fused,
                    ranks: RetrieverRanks {
                        lexical: c.lexical,
                        facts: c.facts,
                        vector: c.vector,
                    },
                    bm25: c.bm25,
                    cosine: c.cosine,
                    embed_model: c.cosine.and(vector.map(|v| v.model.to_owned())),
                    ranking: ranking.id.into(),
                },
                why,
                class,
                fetch: String::new(),
            });
        }
        Ok(SearchPage {
            hits,
            next,
            answered_by: host.to_owned(),
            class: query.class.into(),
            partial,
            coverage: SearchCoverage {
                vector: coverage_vector,
                content: ContentCoverage::None,
                missing_hosts: Vec::new(),
                scanned_bytes: 0,
            },
        })
    }
}

/// The first sentence or line of `text`, at most 200 bytes, cut at a character boundary.
fn line(text: &str) -> String {
    let text = text.trim();
    let end = text
        .find(['\n'])
        .into_iter()
        .chain(text.find(". ").map(|i| i + 1))
        .min()
        .unwrap_or(text.len());
    let mut cut = end.min(200);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_one_sentence_within_200_bytes() {
        assert_eq!(line("First part. Second part."), "First part.");
        assert_eq!(line("One line\nnext"), "One line");
        let long = "é".repeat(150);
        assert!(line(&long).len() <= 200);
        assert!(line(&long).chars().all(|c| c == 'é'));
    }
}
