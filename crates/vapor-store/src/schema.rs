// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::sync::OnceLock;

#[cfg(test)]
#[path = "schema_inputs.rs"]
mod inputs;

const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/schema.z"));
const SIZE: usize = include!(concat!(env!("OUT_DIR"), "/schema.len"));

type Stages = [String; 9];

fn decode(bytes: &[u8], size: usize) -> Option<Stages> {
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size).ok()?;
    if raw.len() != size {
        return None;
    }
    let mut parts = std::str::from_utf8(&raw).ok()?.split("\0\0");
    let groups: [&str; 9] = std::array::from_fn(|_| parts.next().unwrap_or_default());
    let [initial, clocks, _, queue, answers, _, _, _, review] = groups;
    if parts.next().is_some()
        || [initial, clocks, queue, answers, review]
            .iter()
            .any(|s| s.contains('\0'))
        || groups.iter().any(|s| s.split('\0').any(str::is_empty))
    {
        return None;
    }
    Some(groups.map(str::to_owned))
}

pub(super) fn scripts() -> Result<&'static Stages, String> {
    static SQL: OnceLock<Option<Stages>> = OnceLock::new();
    SQL.get_or_init(|| decode(PACKED, SIZE))
        .as_ref()
        .ok_or_else(|| "Cannot read the embedded database schema. Reinstall Vapor.".into())
}

pub(super) fn upload_scripts() -> Result<[&'static str; 3], String> {
    let [_, _, _, queue, answers, _, _, _, review] = scripts()?;
    Ok([queue, answers, review])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cached_schema_keeps_each_file_and_migration_boundary() {
        let stages = scripts().unwrap();
        assert!(std::ptr::eq(stages, scripts().unwrap()));
        assert!(PACKED.len() < SIZE);
        assert_eq!(stages.len(), inputs::STAGES.len());
        for (stage, files) in stages.iter().zip(inputs::STAGES) {
            assert_eq!(stage.split('\0').collect::<Vec<_>>(), files);
        }
    }

    #[test]
    fn upload_upgrades_use_the_same_sql_in_the_same_digest_order() {
        assert_eq!(
            upload_scripts().unwrap(),
            [
                include_str!("replication/queue.sql"),
                include_str!("forum_answers.sql"),
                include_str!("replication/uploads.sql"),
            ]
        );
    }

    #[test]
    fn malformed_schema_cannot_start_a_migration() {
        assert!(decode(&PACKED[..PACKED.len() - 1], SIZE).is_none());
        assert!(decode(PACKED, SIZE - 1).is_none());
        assert!(decode(PACKED, SIZE + 1).is_none());
        let good = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
        let unpack = |raw: &[u8]| {
            let bytes = miniz_oxide::deflate::compress_to_vec_zlib(raw, 1);
            decode(&bytes, raw.len())
        };
        let mut bytes = good.join("\0\0").into_bytes();
        assert!(unpack(&bytes).is_some());
        bytes[0] = 0xff;
        assert!(unpack(&bytes).is_none());
        assert!(unpack(good[1..].join("\0\0").as_bytes()).is_none());
        assert!(unpack(good.repeat(2).join("\0\0").as_bytes()).is_none());
        for i in 0..good.len() {
            for invalid in ["", "\0a", "a\0"] {
                let mut groups = good;
                groups[i] = invalid;
                assert!(unpack(groups.join("\0\0").as_bytes()).is_none());
            }
            let mut groups = good;
            groups[i] = "a\0b";
            assert_eq!(
                unpack(groups.join("\0\0").as_bytes()).is_some(),
                matches!(i, 2 | 5 | 6 | 7)
            );
        }
    }
}
