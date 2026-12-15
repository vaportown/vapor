// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::sync::OnceLock;

#[cfg(test)]
#[path = "schema_inputs.rs"]
mod inputs;

const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/schema.z"));
const SIZE: usize = include!(concat!(env!("OUT_DIR"), "/schema.len"));

fn decode(bytes: &[u8], size: usize) -> Option<[String; 5]> {
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size).ok()?;
    if raw.len() != size {
        return None;
    }
    let mut parts = std::str::from_utf8(&raw).ok()?.split("\0\0");
    let groups = [
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    ];
    if parts.next().is_some()
        || groups[..2].iter().any(|s| s.contains('\0'))
        || groups.iter().any(|s| s.split('\0').any(str::is_empty))
    {
        return None;
    }
    Some(groups.map(str::to_owned))
}

pub(super) fn scripts() -> Result<&'static [String; 5], String> {
    static SQL: OnceLock<Option<[String; 5]>> = OnceLock::new();
    SQL.get_or_init(|| decode(PACKED, SIZE))
        .as_ref()
        .ok_or_else(|| "Cannot read the embedded database schema. Reinstall Vapor.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cached_schema_keeps_each_file_and_migration_boundary() {
        let stages = scripts().unwrap();
        assert!(std::ptr::eq(stages, scripts().unwrap()));
        assert!(PACKED.len() < SIZE);
        for (stage, files) in stages.iter().zip(inputs::STAGES) {
            assert_eq!(stage.split('\0').collect::<Vec<_>>(), files);
        }
    }

    #[test]
    fn malformed_schema_cannot_start_a_migration() {
        assert!(decode(&PACKED[..PACKED.len() - 1], SIZE).is_none());
        assert!(decode(PACKED, SIZE - 1).is_none());
        assert!(decode(PACKED, SIZE + 1).is_none());
        for bad in [
            b"a\0\0b\0\0c\0\0d".as_slice(),
            b"a\0\0b\0\0c\0\0d\0\0e\0\0f",
            b"a\0\0b\0\0c\0\0d\0\0\xff",
            b"a\0\0b\0\0\0c\0\0d\0\0e",
            b"a\0\0b\0\0c\0\0d\0\0e\0",
            b"a\0b\0\0b\0\0c\0\0d\0\0e",
        ] {
            let bytes = miniz_oxide::deflate::compress_to_vec_zlib(bad, 1);
            assert!(decode(&bytes, bad.len()).is_none());
        }
    }
}
