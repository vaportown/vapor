// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every ranking parameter, in versioned tables. A change to a value is a new
//! version, reviewed with an evaluation result; hits name the version that ranked them.

/// The parameters of one ranking version.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ranking {
    pub id: &'static str,
    /// Reciprocal rank fusion constant (Cormack, Clarke, and Büttcher, SIGIR 2009).
    pub rrf_k: f64,
    /// Multiplier for a kept decision.
    pub kept: f64,
    /// Multiplier for a document in the project of the query's `near` reference.
    pub own_project: f64,
    /// Recency multiplier `1 + recency_weight * e^(-age / recency_days)`; zero turns it off.
    pub recency_weight: f64,
    pub recency_days: f64,
    /// The vector pass keeps `max(limit * vector_pool_per_hit, vector_pool_min)` candidates.
    pub vector_pool_per_hit: usize,
    pub vector_pool_min: usize,
    /// The lexical list keeps `max(limit * lexical_pool_per_hit, lexical_pool_min)` matches.
    pub lexical_pool_per_hit: usize,
    pub lexical_pool_min: usize,
    /// BM25 column weights for title, text, and identifiers.
    pub bm25_weights: [f64; 3],
}

impl Ranking {
    #[must_use]
    pub fn vector_pool(&self, limit: usize) -> usize {
        limit
            .saturating_mul(self.vector_pool_per_hit)
            .max(self.vector_pool_min)
    }

    #[must_use]
    pub fn lexical_pool(&self, limit: usize) -> usize {
        limit
            .saturating_mul(self.lexical_pool_per_hit)
            .max(self.lexical_pool_min)
    }

    /// The recency multiplier for a document `age_ms` old.
    #[must_use]
    pub fn recency(&self, age_ms: u64) -> f64 {
        let days = age_ms as f64 / 86_400_000.0;
        1.0 + self.recency_weight * (-days / self.recency_days).exp()
    }
}

/// What `GET /v1/forum/search` and the first form of `vapor search` rank with. It is
/// frozen: their output stays byte for byte what it was before `search.db`.
pub const RANKING_V0: Ranking = Ranking {
    id: "ranking.v0",
    rrf_k: 60.0,
    kept: 1.4,
    own_project: 1.0,
    recency_weight: 0.0,
    recency_days: 30.0,
    vector_pool_per_hit: 8,
    vector_pool_min: 64,
    lexical_pool_per_hit: 4,
    lexical_pool_min: 32,
    bm25_weights: [1.0, 1.0, 1.0],
};

/// The ranking of `SearchQuery`.
pub const RANKING_V1: Ranking = Ranking {
    id: "ranking.v1",
    rrf_k: 60.0,
    kept: 1.4,
    own_project: 1.2,
    recency_weight: 0.15,
    recency_days: 30.0,
    vector_pool_per_hit: 20,
    vector_pool_min: 400,
    lexical_pool_per_hit: 20,
    lexical_pool_min: 400,
    bm25_weights: [4.0, 1.0, 3.0],
};

/// Every version, oldest first.
// spec[impl search.rank.fused]
pub const RANKINGS: [Ranking; 2] = [RANKING_V0, RANKING_V1];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_unique_and_the_legacy_pools_are_unchanged() {
        assert_ne!(RANKINGS[0].id, RANKINGS[1].id);
        assert_eq!(RANKING_V0.vector_pool(5), 64);
        assert_eq!(RANKING_V0.vector_pool(20), 160);
        assert_eq!(RANKING_V0.lexical_pool(20), 80);
        assert_eq!(RANKING_V1.vector_pool(8), 400);
        assert_eq!(RANKING_V0.recency(0), 1.0);
        assert!((RANKING_V1.recency(0) - 1.15).abs() < 1e-12);
        assert!(RANKING_V1.recency(365 * 86_400_000) < 1.0001);
    }
}
