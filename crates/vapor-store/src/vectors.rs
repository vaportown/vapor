// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The feature-hashed `256d int8` and `256-bit` vectors that `_vapor_vec_index` stores
//! for a document until the local embedding service replaces them.

/// Deterministically embeds text into a normalized `256d int8` vector and packed `256-bit` (`32-byte`)
/// sign-quantized binary vector using signed token + character-trigram feature hashing.
///
/// Used as the zero-latency standalone fallback when the hardware `VaporML` (`EmbeddingGemma 2`)
/// helper socket is absent (e.g. headless Linux / CI / unit tests).
#[must_use]
pub fn embed_text_256d(text: &str) -> ([i8; 256], [u8; 32]) {
    let mut accum = [0.0f32; 256];
    let lower = text.to_lowercase();

    // Word unigram + bigram features (higher weight for semantic/identifier recall).
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|w| !w.is_empty())
        .collect();

    for (idx, word) in words.iter().enumerate() {
        accumulate_feature(&mut accum, word.as_bytes(), 0x9E37_79B9_7F4A_7C15, 2.5);
        if let Some(next) = words.get(idx + 1) {
            let mut bigram = Vec::with_capacity(word.len() + 1 + next.len());
            bigram.extend_from_slice(word.as_bytes());
            bigram.push(b' ');
            bigram.extend_from_slice(next.as_bytes());
            accumulate_feature(&mut accum, &bigram, 0xBF58_476D_1CE4_E5B9, 1.5);
        }
    }

    // Character 3-grams for morphological & typo resilience.
    let chars: Vec<char> = lower.chars().take(2048).collect();
    for win in chars.windows(3) {
        let mut buf = [0u8; 12];
        let mut n = 0;
        for ch in win {
            n += ch.encode_utf8(&mut buf[n..]).len();
        }
        accumulate_feature(&mut accum, &buf[..n], 0x94D0_49BB_1331_11EB, 0.6);
    }

    // L2 normalize and quantize to [-127, 127] int8 + 256-bit sign bits.
    let norm = accum.iter().map(|v| v * v).sum::<f32>().sqrt();
    let mut vec_int8 = [0i8; 256];
    let mut vec_bits = [0u8; 32];

    if norm > 1e-6 {
        let max_abs = accum
            .iter()
            .map(|v| (v / norm).abs())
            .fold(1e-6f32, f32::max);
        let scale = 127.0 / max_abs;
        for (i, &val) in accum.iter().enumerate() {
            let q = ((val / norm) * scale).round().clamp(-127.0, 127.0) as i8;
            vec_int8[i] = q;
            if val >= 0.0 {
                vec_bits[i / 8] |= 1u8 << (i % 8);
            }
        }
    }

    (vec_int8, vec_bits)
}

fn accumulate_feature(accum: &mut [f32; 256], bytes: &[u8], seed: u64, weight: f32) {
    let mut h = seed;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x1000_0000_01B3);
    }
    // Project each feature into 4 signed coordinates (CountSketch / sparse JL projection).
    for k in 0..4u64 {
        let mix = splitmix64(h.wrapping_add(k.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
        let dim = (mix & 0xFF) as usize;
        let sign = if ((mix >> 8) & 1) == 0 {
            weight
        } else {
            -weight
        };
        accum[dim] += sign;
    }
}

const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}
