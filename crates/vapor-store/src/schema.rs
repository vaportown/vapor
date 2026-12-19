// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::sync::OnceLock;

#[cfg(test)]
#[path = "schema_inputs.rs"]
mod inputs;

const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/schema.z"));
const SIZE: usize = include!(concat!(env!("OUT_DIR"), "/schema.len"));

type Stages = [String; 9];

fn unpack(bytes: &[u8], size: usize) -> Option<String> {
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size).ok()?;
    if raw.len() != size {
        return None;
    }
    String::from_utf8(raw).ok()
}

fn bad_schema() -> String {
    "Cannot read the embedded database schema. Reinstall Vapor.".into()
}

fn decode(bytes: &[u8], size: usize) -> Option<Stages> {
    let sql = unpack(bytes, size)?;
    let mut parts = sql.split("\0\0");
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
        .ok_or_else(bad_schema)
}

pub(super) fn upload_scripts() -> Result<[&'static str; 3], String> {
    let [_, _, _, queue, answers, _, _, _, review] = scripts()?;
    Ok([queue, answers, review])
}

include!("schema_groups.rs");

// These statements run at different points in separate transactions. Decode the
// bytes once on demand. Each caller decides when to apply its file.
macro_rules! group {
    ($name:ident, $ty:ident, $($field:ident => $file:literal,)+) => {
        pub(super) struct $ty {
            $(pub(super) $field: String,)+
        }
        impl $ty {
            fn parse(sql: &str) -> Option<Self> {
                let mut files = sql.split('\0');
                let table = Self {
                    $($field: files.next().filter(|s| !s.is_empty())?.to_owned(),)+
                };
                files.next().is_none().then_some(table)
            }
        }

        pub(super) fn $name() -> Result<&'static $ty, String> {
            static SQL: OnceLock<Option<$ty>> = OnceLock::new();
            const BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/", stringify!($name), ".z"));
            // One NUL separator between each pair of adjacent files.
            const SIZE: usize = 0 $(+ 1 + include_bytes!($file).len())+ - 1;
            SQL.get_or_init(|| $ty::parse(&unpack(BYTES, SIZE)?))
                .as_ref()
                .ok_or_else(bad_schema)
        }
    };
}
schema_groups!(group);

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
    fn deferred_files_match_their_sources() {
        macro_rules! compare {
            ($name:ident, $ty:ident, $($field:ident => $file:literal,)+) => {{
                let files = $name().unwrap();
                $(assert_eq!(files.$field, include_str!($file));)+

                let scripts = [$(include_str!($file)),+];
                assert!($ty::parse(&scripts[1..].join("\0")).is_none());
                assert!($ty::parse(&(scripts.join("\0") + "\0extra")).is_none());
                let mut empty = scripts;
                empty[1] = "";
                assert!($ty::parse(&empty.join("\0")).is_none());
            }};
        }
        schema_groups!(compare);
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
