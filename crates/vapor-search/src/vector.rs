// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Brute-force vector search in two passes: a `256-bit` Hamming scan keeps a
//! candidate pool, and `256d int8` cosine rescoring orders it. `fuse_two_pass_and_fts`
//! is the fusion `/v1/forum/search` has always used, with its parameters in
//! `ranking.v0`.

use crate::ranking::Ranking;
use std::collections::HashMap;
use vapor_proto::HybridSearchHit;

/// Computes exact `256-bit` Hamming distance (`0..=256`) using `4 × u64` XOR + `count_ones()`.
#[must_use]
pub fn hamming_distance_256(a: &[u8; 32], b: &[u8; 32]) -> u32 {
    let mut dist = 0u32;
    for chunk_idx in 0..4 {
        let off = chunk_idx * 8;
        let wa = u64::from_le_bytes(a[off..off + 8].try_into().expect("8 bytes"));
        let wb = u64::from_le_bytes(b[off..off + 8].try_into().expect("8 bytes"));
        dist += (wa ^ wb).count_ones();
    }
    dist
}

/// Computes exact cosine similarity (`-1.0..=1.0`) between two `256d int8` vectors.
#[must_use]
pub fn cosine_similarity_int8(a: &[i8; 256], b: &[i8; 256]) -> f64 {
    let mut dot: i64 = 0;
    let mut norm_a: i64 = 0;
    let mut norm_b: i64 = 0;
    for i in 0..256 {
        let va = i64::from(a[i]);
        let vb = i64::from(b[i]);
        dot += va * vb;
        norm_a += va * va;
        norm_b += vb * vb;
    }
    if norm_a == 0 || norm_b == 0 {
        return 0.0;
    }
    (dot as f64) / ((norm_a as f64).sqrt() * (norm_b as f64).sqrt())
}

/// Ranks `candidates` (id, `int8` vector, bits) against a query: the `cap` nearest by
/// Hamming distance, rescored by cosine, keeping those above 0.01, best first. Ties
/// break by id, so the order does not depend on the order of `candidates`.
#[must_use]
pub fn two_pass(
    candidates: &[(&str, &[i8; 256], &[u8; 32])],
    query_int8: &[i8; 256],
    query_bits: &[u8; 32],
    cap: usize,
) -> Vec<(usize, f64)> {
    rank_candidates(candidates, query_bits, cap, |bytes| {
        cosine_similarity_int8(query_int8, bytes)
    })
}

// spec[impl search.rank.fused]
pub(crate) fn rank_candidates<T>(
    candidates: &[(&str, T, &[u8; 32])],
    query_bits: &[u8; 32],
    cap: usize,
    cosine: impl Fn(&T) -> f64,
) -> Vec<(usize, f64)> {
    if cap == 0 {
        return Vec::new();
    }
    let mut coarse: Vec<(usize, u32)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| (idx, hamming_distance_256(query_bits, c.2)))
        .collect();
    let by_distance = |a: &(usize, u32), b: &(usize, u32)| {
        a.1.cmp(&b.1)
            .then_with(|| candidates[a.0].0.cmp(candidates[b.0].0))
    };
    if cap < coarse.len() / 2 {
        // Selection can permute ties. The input index reproduces the stable
        // sort even when equal IDs fall on opposite sides of the cutoff.
        let order =
            |a: &(usize, u32), b: &(usize, u32)| by_distance(a, b).then_with(|| a.0.cmp(&b.0));
        coarse.select_nth_unstable_by(cap, order);
        coarse.truncate(cap);
        coarse.sort_unstable_by(order);
    } else {
        coarse.sort_by(by_distance);
        coarse.truncate(cap);
    }
    let mut rescored: Vec<(usize, f64)> = coarse
        .into_iter()
        .map(|(idx, _)| (idx, cosine(&candidates[idx].1)))
        .filter(|(_, sim)| *sim > 0.01)
        .collect();
    rescored.sort_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| candidates[a.0].0.cmp(candidates[b.0].0))
    });
    rescored
}

/// A legacy search document and its vector, as `/v1/forum/search` ranks it.
#[derive(Debug, Clone)]
pub struct IndexedDoc {
    pub kind: String,
    pub body: String,
    pub project: String,
    pub is_kept_decision: bool,
    pub doc_id: String,
    pub vec_bits: [u8; 32],
    pub vec_int8: [i8; 256],
    pub query_space: bool,
    pub title: String,
}

/// Fuses the two-pass vector order with the `FTS5` BM25 order by reciprocal rank,
/// then multiplies kept decisions by `ranking.kept`.
#[must_use]
pub fn fuse_two_pass_and_fts(
    docs: &[IndexedDoc],
    fts_ranked_doc_ids: &[String],
    query_int8: &[i8; 256],
    query_bits: &[u8; 32],
    limit: usize,
    ranking: &Ranking,
) -> Vec<HybridSearchHit> {
    if limit == 0 || (docs.is_empty() && fts_ranked_doc_ids.is_empty()) {
        return Vec::new();
    }

    let coarse_cap = ranking.vector_pool(limit);
    let space: Vec<usize> = (0..docs.len()).filter(|&i| docs[i].query_space).collect();
    let candidates: Vec<(&str, &[i8; 256], &[u8; 32])> = space
        .iter()
        .map(|&i| {
            (
                docs[i].doc_id.as_str(),
                &docs[i].vec_int8,
                &docs[i].vec_bits,
            )
        })
        .collect();
    let rescored: Vec<(usize, f64)> = two_pass(&candidates, query_int8, query_bits, coarse_cap)
        .into_iter()
        .map(|(idx, sim)| (space[idx], sim))
        .collect();

    // Map doc_id -> metadata & accumulate RRF scores.
    let mut by_id: HashMap<&str, &IndexedDoc> = HashMap::with_capacity(docs.len());
    for d in docs {
        by_id.insert(d.doc_id.as_str(), d);
    }

    let mut rrf_scores: HashMap<String, f64> = HashMap::new();
    for (rank, (idx, _sim)) in rescored.iter().enumerate() {
        let doc_id = &docs[*idx].doc_id;
        *rrf_scores.entry(doc_id.clone()).or_default() += 1.0 / (ranking.rrf_k + (rank + 1) as f64);
    }
    for (rank, doc_id) in fts_ranked_doc_ids.iter().enumerate() {
        *rrf_scores.entry(doc_id.clone()).or_default() += 1.0 / (ranking.rrf_k + (rank + 1) as f64);
    }

    let mut hits: Vec<HybridSearchHit> = rrf_scores
        .into_iter()
        .filter_map(|(doc_id, base_score)| {
            let doc = by_id.get(doc_id.as_str())?;
            let boosted = doc.is_kept_decision;
            let rrf_score = if boosted {
                base_score * ranking.kept
            } else {
                base_score
            };
            let snippet = truncate_chars(&doc.body, 160);
            Some(HybridSearchHit {
                doc_id,
                kind: doc.kind.clone(),
                project: doc.project.clone(),
                title: doc.title.clone(),
                snippet,
                rrf_score,
                kept_decision_boosted: boosted,
            })
        })
        .collect();

    hits.sort_by(|a, b| {
        b.rrf_score
            .total_cmp(&a.rrf_score)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    hits.truncate(limit);
    hits
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
