// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Text the CLI reads only when a person requests the guide or a history import.

fn decode(bytes: &[u8], size: usize) -> Result<String, String> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size)
        .ok()
        .filter(|text| text.len() == size)
        .and_then(|text| String::from_utf8(text).ok())
        .ok_or_else(|| "Cannot read an embedded Vapor resource. Reinstall Vapor.".into())
}

pub(crate) fn guide() -> Result<String, String> {
    const SIZE: usize = include_bytes!("guide.md").len();
    decode(include_bytes!(concat!(env!("OUT_DIR"), "/guide.z")), SIZE)
}

pub(crate) fn importer() -> Result<String, String> {
    const SIZE: usize = include_bytes!("../../../scripts/backfill-prompt-history.py").len();
    decode(include_bytes!(concat!(env!("OUT_DIR"), "/import.z")), SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_text_matches_both_sources_byte_for_byte() {
        assert_eq!(guide().unwrap(), include_str!("guide.md"));
        assert_eq!(
            importer().unwrap(),
            include_str!("../../../scripts/backfill-prompt-history.py")
        );
    }

    #[test]
    fn reject_truncation_invalid_utf8_and_either_size_mismatch() {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/import.z"));
        let size = include_bytes!("../../../scripts/backfill-prompt-history.py").len();
        assert!(decode(&bytes[..bytes.len() - 1], size).is_err());
        assert!(decode(bytes, size + 1).is_err());
        assert!(decode(bytes, size - 1).is_err());
        let bad_text = miniz_oxide::deflate::compress_to_vec_zlib(&[0xff], 1);
        assert!(decode(&bad_text, 1).is_err());
    }
}
