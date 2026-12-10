// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Optional local passage embeddings. A queued write still has to identify the
//! current text of the current document after model inference finishes.

use super::{bump, invalid};
use crate::{QueryVector, SearchError, SearchIndex, vector::cosine_similarity_int8};
use serde::Serialize;
use std::collections::HashMap;
use vapor_store::sqlite_ffi::SqlVal;

pub const GENERATION: &str = concat!(
    "mlx-community/embeddinggemma-2-4bit@8ab839e127cb8cb305edd71fb7a02c82f2d49ab3/",
    "tokenizer-4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4/",
    "mlx-swift-lm-d8d2de27f4d5e8b90e28e1759af4489021f4154f/",
    "search-query+untitled-document/256-peak-int8-sign-lsb-v1"
);
pub const BATCH: usize = 8;
const CANDIDATE_LIMIT: usize = 32768;

pub struct PendingPassage {
    pub doc: String,
    pub text: String,
    source_version: String,
}

impl SearchIndex {
    // spec[impl search.vector.local]
    pub fn pending_history_passages(&self, host: &str) -> Result<Vec<PendingPassage>, SearchError> {
        self.conn
            .query(
                "SELECT d.doc,d.text,d.source_version FROM docs d
             LEFT JOIN vecs v ON v.doc=d.id AND v.model=?2
             WHERE d.host=?1 AND d.kind IN ('chunk','turn') AND v.doc IS NULL ORDER BY d.at_ms DESC,d.doc LIMIT ?3",
                &[host.into(), GENERATION.into(), (BATCH as i64).into()],
            )
            .map_err(SearchError::from_index)
            .map(|rows| {
                rows.iter()
                    .map(|r| PendingPassage {
                        doc: r.get_string(0),
                        text: r.get_string(1),
                        source_version: r.get_string(2),
                    })
                    .collect()
            })
    }

    pub fn write_history_vectors(
        &self,
        host: &str,
        passages: &[PendingPassage],
        vectors: &[([i8; 256], [u8; 32])],
    ) -> Result<usize, SearchError> {
        if passages.len() > BATCH
            || passages.len() != vectors.len()
            || vectors.iter().any(|(v, _)| v.iter().all(|x| *x == 0))
        {
            return Err(invalid("Invalid history embedding batch"));
        }
        self.conn.with_tx(|conn| {
            let mut changed=0;
            for (p,(int8,bits)) in passages.iter().zip(vectors) {
                let bytes=int8.map(|v|v as u8).to_vec();
                changed+=conn.execute_cached(
                    "INSERT INTO vecs(doc,model,bits,i8)
                     SELECT d.id,?5,?6,?7 FROM docs d
                     WHERE d.doc=?1 AND d.host=?2 AND d.source_version=?3 AND d.text=?4 AND d.kind IN ('chunk','turn')
                     ON CONFLICT(doc) DO UPDATE SET model=excluded.model,bits=excluded.bits,i8=excluded.i8
                     WHERE vecs.model!=excluded.model",
                     &[p.doc.as_str().into(),host.into(),p.source_version.as_str().into(),
                       p.text.as_str().into(),GENERATION.into(),bits.to_vec().into(),bytes.into()])?;
            }
            if changed>0 {bump(conn)?;}
            Ok(changed)
        }).map_err(SearchError::from_index)
    }

    pub fn history_vectors_ready(&self, host: &str, q: &super::Query) -> Result<bool, SearchError> {
        q.validate()?;
        let params = [
            host.into(),
            q.project.as_deref().unwrap_or("").into(),
            (q.after.unwrap_or(0) * 1000).into(),
            (q.before.unwrap_or(253402300799) * 1000).into(),
            GENERATION.into(),
        ];
        let sql = format!(
            "SELECT count(*),count(v.doc) FROM docs d LEFT JOIN vecs v ON v.doc=d.id AND v.model=?5 WHERE {}",
            super::FILTER
        );
        let rows = self
            .conn
            .query(&sql, &params)
            .map_err(SearchError::from_index)?;
        Ok(rows.first().is_some_and(|r| {
            let count = r.get_u64(0);
            count > 0 && count <= CANDIDATE_LIMIT as u64 && count == r.get_u64(1)
        }))
    }
    /// Resolve the best available passage per document. A partial or oversized corpus
    /// falls back to lexical search; the interface can always show that fact.
    pub(super) fn history_dense_ranks(
        &self,
        filter: &str,
        args: &[SqlVal],
        vector: QueryVector<'_>,
    ) -> Result<Vec<DenseHit>, SearchError> {
        if vector.model != GENERATION {
            return Ok(Vec::new());
        }
        let mut args = args.to_vec();
        args.push(GENERATION.into());
        args.push(((CANDIDATE_LIMIT + 1) as i64).into());
        let rows=self.conn.query(&format!(
            "SELECT d.source_kind,d.doc,v.i8 FROM docs d LEFT JOIN vecs v ON d.id=v.doc AND v.model=?5
             WHERE {filter} ORDER BY d.id LIMIT ?6"),&args).map_err(SearchError::from_index)?;
        if rows.len() > CANDIDATE_LIMIT {
            return Ok(Vec::new());
        }
        let mut hits: HashMap<String, (String, f64)> = HashMap::new();
        for row in rows {
            let Ok(bytes): Result<[u8; 256], _> = row.get_blob(2).try_into() else {
                return Ok(Vec::new());
            };
            let score = cosine_similarity_int8(vector.int8, &bytes.map(|v| v as i8));
            let doc = row.get_string(1);
            let best = hits
                .entry(row.get_string(0))
                .or_insert((doc.clone(), score));
            if score > best.1 || (score == best.1 && doc < best.0) {
                *best = (doc, score);
            }
        }
        let mut ranked: Vec<_> = hits
            .into_iter()
            .filter(|(_, (_, score))| *score > 0.01)
            .collect();
        ranked.sort_unstable_by(|a, b| b.1.1.total_cmp(&a.1.1).then_with(|| a.0.cmp(&b.0)));
        Ok(ranked
            .into_iter()
            .enumerate()
            .map(|(n, (root, (doc, _)))| DenseHit {
                root,
                doc,
                rank: n + 1,
            })
            .collect())
    }
}

#[derive(Serialize)]
pub(super) struct DenseHit {
    root: String,
    doc: String,
    rank: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Batch, Change, Kind, Query};

    const SESSION: &str = "codex:000000000000000000000001";

    fn batch(n: u64, text: &str) -> Batch {
        Batch {
            session_id: SESSION.into(),
            project: Some("private-fixture".into()),
            changes: vec![Change::Upsert {
                exchange_id: format!("e_{n:024x}"),
                started_at_secs: n,
                text: text.into(),
                kind: Kind::Prompt,
            }],
        }
    }

    #[test]
    // spec[verify search.vector.optional]
    fn complete_local_vectors_enable_requested_semantic_retrieval_and_stale_writes_cannot_return() {
        let db = SearchIndex::open_in_memory().unwrap();
        db.history_apply(
            "host",
            batch(1, "The drawbridge operator has reopened the gate."),
        )
        .unwrap();
        db.history_apply("host", batch(2, "I planted beans by the western fence."))
            .unwrap();
        let query = Query {
            q: "passageway".into(),
            hybrid: true,
            ..Default::default()
        };
        let (mut meaning, mut distractor) = ([0i8; 256], [0i8; 256]);
        meaning[0] = 98;
        distractor[1] = 97;
        let probe = QueryVector {
            model: GENERATION,
            int8: &meaning,
            bits: &[0; 32],
        };
        let pending = db.pending_history_passages("host").unwrap();
        assert_eq!(pending.len(), 2);
        let vectorise = |p: &PendingPassage| {
            if p.text.contains("drawbridge") {
                (meaning, [0; 32])
            } else {
                (distractor, [0; 32])
            }
        };
        assert_eq!(
            db.write_history_vectors("host", &pending[..1], &[vectorise(&pending[0])])
                .unwrap(),
            1
        );
        assert!(!db.history_vectors_ready("host", &query).unwrap());
        let partial = db
            .history_page_with_vector("host", &query, Some(probe))
            .unwrap();
        assert!(!partial.used_vectors && partial.items.is_empty());
        let rest = db.pending_history_passages("host").unwrap();
        assert_eq!(
            db.write_history_vectors("host", &rest, &[vectorise(&rest[0])])
                .unwrap(),
            1
        );
        assert!(db.history_vectors_ready("host", &query).unwrap());
        let found = db
            .history_page_with_vector("host", &query, Some(probe))
            .unwrap();
        assert!(found.used_vectors);
        assert_eq!(found.items.len(), 1);
        assert!(found.items[0].excerpt.contains("drawbridge"));
        db.conn
            .execute(
                "UPDATE vecs SET model='embeddinggemma-2' WHERE doc=(SELECT MIN(doc) FROM vecs)",
                &[],
            )
            .unwrap();
        assert!(!db.history_vectors_ready("host", &query).unwrap());
        assert!(
            !db.history_page_with_vector("host", &query, Some(probe))
                .unwrap()
                .used_vectors
        );
        let outdated = db.pending_history_passages("host").unwrap();
        assert_eq!(outdated.len(), 1);
        assert_eq!(
            db.write_history_vectors("host", &outdated, &[vectorise(&outdated[0])])
                .unwrap(),
            1
        );
        assert!(db.history_vectors_ready("host", &query).unwrap());
        assert!(
            !db.history_page_with_vector(
                "host",
                &query,
                Some(QueryVector {
                    model: "embeddinggemma-2",
                    ..probe
                })
            )
            .unwrap()
            .used_vectors
        );
        let normal = Query {
            q: "passageway".into(),
            ..Default::default()
        };
        assert!(
            !db.history_page_with_vector("host", &normal, Some(probe))
                .unwrap()
                .used_vectors
        );
        db.history_apply("host", batch(1, "The invoice was amended."))
            .unwrap();
        assert_eq!(
            db.write_history_vectors("host", &rest, &[vectorise(&rest[0])])
                .unwrap(),
            0
        );
        assert!(!db.history_vectors_ready("host", &query).unwrap());
        let queued = db.pending_history_passages("host").unwrap();
        db.history_forget("host", SESSION).unwrap();
        assert_eq!(
            db.write_history_vectors("host", &queued, &[vectorise(&queued[0])])
                .unwrap(),
            0
        );
        assert!(db.conn.query("SELECT 1 FROM vecs", &[]).unwrap().is_empty());
    }
}
