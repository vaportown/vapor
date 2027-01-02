// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.show-all] The daemon receives bounded bytes, never file names or
//! remote addresses. Publish a fresh static RGBA PNG without ancillary chunks.

use super::{Content, Refused, bad_request};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use vapor_notify::record::Decision;
use vapor_proto::home::{
    Comparison, DECISION_IMAGE_BYTES, DECISION_IMAGE_PIXELS, DECISION_IMAGE_SIDE,
};
use vapor_store::notifications::DecisionImages;

/// Only this route accepts a body large enough for a pair of pictures.
#[derive(Clone)]
pub(super) struct Upload;

pub(super) struct Prepared {
    pub revision: [u8; 32],
    pub images: Option<DecisionImages>,
}

pub(super) fn prepare(
    content: &mut Content,
    decision: Decision<Comparison>,
) -> Result<Prepared, Refused> {
    content.request = Some(decision.request().map_err(bad_request)?);
    content.check().map_err(bad_request)?;
    // [queue.person-answers] Fixed order, JSON framing, and fixed-length digests
    // bind the words, order of choices, and displayed pixels to the same revision.
    let mut hash = Sha256::new();
    hash.update(b"vapor/decision/v1");
    hash.update(
        serde_json::to_vec(&(
            &content.title,
            &content.body,
            &decision.choices,
            &decision.recommend,
            &decision.consequence,
        ))
        .map_err(bad_request)?,
    );
    let images = match decision.comparison {
        None => None,
        Some(pair) => Some(DecisionImages {
            before: picture(&pair.before, &mut hash)?,
            after: picture(&pair.after, &mut hash)?,
        }),
    };
    let revision = hash.finalize();
    let display = format!("{revision:x}");
    content.detail = Some(format!(
        "Recommendation · {}\nConsequence · {}\nRevision {}",
        decision.recommend,
        decision.consequence,
        &display[..12]
    ));
    Ok(Prepared {
        revision: revision.into(),
        images,
    })
}

fn picture(encoded: &str, hash: &mut Sha256) -> Result<Vec<u8>, Refused> {
    let invalid = || {
        bad_request(
            "Each picture must be a static PNG of up to 2 MiB before and after conversion, 2,097,152 pixels, and 4,096 pixels on each side.",
        )
    };
    if encoded.len() > DECISION_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err(invalid());
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| invalid())?;
    if bytes.len() > DECISION_IMAGE_BYTES {
        return Err(invalid());
    }
    normalize(&bytes, hash).ok_or_else(invalid)
}

// The decoder stops at the first IEND. Refuse extra frames or a second
// image after that marker, so the person sees the whole supplied picture.
fn single_image(bytes: &[u8]) -> bool {
    let Some(mut chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    while let [a, b, c, d, rest @ ..] = chunks {
        let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
        let Some(tail) = rest.get(length.saturating_add(8)..) else {
            return false;
        };
        match &rest[..4] {
            b"IEND" => return length == 0 && tail.is_empty(),
            b"acTL" | b"fcTL" | b"fdAT" => return false,
            _ => chunks = tail,
        }
    }
    false
}

fn normalize(bytes: &[u8], hash: &mut Sha256) -> Option<Vec<u8>> {
    if !single_image(bytes) {
        return None;
    }
    let mut decoder = png::Decoder::new_with_limits(
        bytes,
        png::Limits {
            bytes: 24 * 1024 * 1024,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.ignore_checksums(false);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let (width, height) = decoder.read_header_info().ok()?.size();
    if !(1..=DECISION_IMAGE_SIDE).contains(&width)
        || !(1..=DECISION_IMAGE_SIDE).contains(&height)
        || width.checked_mul(height)? > DECISION_IMAGE_PIXELS
    {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut pixels).ok()?;
    reader.finish().ok()?;
    if frame.bit_depth != png::BitDepth::Eight || (frame.width, frame.height) != (width, height) {
        return None;
    }
    pixels.truncate(frame.buffer_size());
    let rgba = if frame.color_type == png::ColorType::Rgba {
        pixels
    } else {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for pixel in pixels.chunks_exact(frame.color_type.samples()) {
            let sample = match *pixel {
                [v] => [v, v, v, 255],
                [v, a] => [v, v, v, a],
                [r, g, b] => [r, g, b, 255],
                _ => return None,
            };
            rgba.extend_from_slice(&sample);
        }
        rgba
    };
    // [queue.person-answers] File comments and compression can change on
    // export. Only the dimensions and pixels reach the person.
    hash.update(width.to_be_bytes());
    hash.update(height.to_be_bytes());
    hash.update(Sha256::digest(&rgba));

    // Bound the encoder as well as the input. Converting a palette image
    // to RGBA can produce a larger compressed result.
    let mut normalized = vec![0; DECISION_IMAGE_BYTES];
    let mut output = normalized.as_mut_slice();
    let mut encoder = png::Encoder::new(&mut output, width, height);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgba).ok()?;
    writer.finish().ok()?;
    let used = DECISION_IMAGE_BYTES - output.len();
    normalized.truncate(used);
    Some(normalized)
}

#[cfg(test)]
mod tests {
    use super::single_image;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 48,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x706e67),
            ..ProptestConfig::default()
        })]
        // [queue.show-all] A length from the caller can never skip past the
        // supplied buffer. A terminal chunk consumes all remaining bytes.
        #[test]
        fn framing_rejects_short_chunks_and_trailing_data(
            length in any::<u32>(), extra in proptest::collection::vec(any::<u8>(),1..96)
        ) {
            let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
            picture.extend_from_slice(&length.to_be_bytes());
            picture.extend_from_slice(b"IDAT");
            picture.extend_from_slice(&extra);
            let _ = single_image(&picture);
            picture.truncate(8);
            picture.extend_from_slice(b"\0\0\0\0IEND\xaeB\x60\x82");
            prop_assert!(single_image(&picture));
            picture.extend_from_slice(&extra);
            prop_assert!(!single_image(&picture));
        }
    }
}
