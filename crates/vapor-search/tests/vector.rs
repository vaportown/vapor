// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use proptest::prelude::*;
use vapor_search::ranking::{RANKING_V0, RANKING_V1};
use vapor_search::vector::{cosine_similarity_int8, hamming_distance_256, two_pass};

type Candidate<'a> = (&'a str, &'a [i8; 256], &'a [u8; 32]);

// Keep a full stable sort as an independent reference at the pool boundary.
// spec[verify search.rank.fused]
fn compare(rows: &[Candidate<'_>], q: &[i8; 256], bits: &[u8; 32], cap: usize) {
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_by_key(|&i| (hamming_distance_256(bits, rows[i].2), rows[i].0));
    let mut expected: Vec<_> = order
        .into_iter()
        .take(cap)
        .map(|i| (i, cosine_similarity_int8(q, rows[i].1)))
        .filter(|(_, score)| *score > 0.01)
        .collect();
    expected.sort_by(|(i, a), (j, b)| b.total_cmp(a).then_with(|| rows[*i].0.cmp(rows[*j].0)));
    let exact = |(i, score): (usize, f64)| (i, score.to_bits());
    assert_eq!(
        two_pass(rows, q, bits, cap)
            .into_iter()
            .map(exact)
            .collect::<Vec<_>>(),
        expected.into_iter().map(exact).collect::<Vec<_>>(),
        "cap {cap}"
    );
}

#[test]
fn distance_id_and_input_order_break_ties_across_both_pool_sizes() {
    let ids = ["z", "a", "é", "e\u{301}", "a"];
    let vectors = [[-128; 256], [127; 256], [0; 256], [1; 256], [127; 256]];
    let masks = [[1; 32], [2; 32], [0; 32], [255; 32]];
    let rows: Vec<_> = (0..1025)
        .map(|i| {
            (
                ids[i % ids.len()],
                &vectors[(i / 3) % vectors.len()],
                &masks[(i / 5) % masks.len()],
            )
        })
        .collect();
    for cap in [
        0,
        1,
        RANKING_V0.vector_pool(1),
        RANKING_V0.vector_pool(20),
        RANKING_V1.vector_pool(20),
        rows.len() - 1,
        rows.len(),
        usize::MAX,
    ] {
        compare(&rows, &[127; 256], &[0; 32], cap);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]
    #[test]
    fn selection_matches_full_ranking(
        input in prop::collection::vec((0..4usize, any::<[i8; 8]>(), any::<u8>()), 0..128),
        q in any::<[i8; 8]>(),
        bits in any::<u8>(),
        cap in 0..130usize,
    ) {
        let vectors: Vec<[i8; 256]> = input.iter().map(|(_, v, _)| std::array::from_fn(|i| v[i % 8])).collect();
        let masks: Vec<_> = input.iter().map(|(_, _, mask)| [*mask; 32]).collect();
        let rows: Vec<_> = input.iter().enumerate().map(|(i, &(id, _, _))| (["b", "a", "a", "d"][id], &vectors[i], &masks[i])).collect();
        compare(&rows, &std::array::from_fn(|i| q[i % 8]), &[bits; 32], cap);
    }
}
