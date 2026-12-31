// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [settings.first-run] Home and the CLI offer the same offline models and disk checks.

/// Free disk reserve required on top of a model's download size before pulling.
pub const DISK_RESERVE_BYTES: u64 = 4 * GIB;

pub const GIB: u64 = 1024 * 1024 * 1024;

/// A curated open model offered during local setup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CuratedModel {
    pub id: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    pub ram_label: &'static str,
    pub download_bytes: u64,
    /// Minimum host physical memory with slight headroom for OS/firmware reservation on Linux.
    pub min_ram_bytes: u64,
    pub min_disk_bytes: u64,
}

/// Curated open models ordered from largest to smallest.
/// Download sizes come from `registry.ollama.ai/v2/library/<model>/manifests/<tag>`.
pub const CURATED: [CuratedModel; 3] = [
    CuratedModel {
        id: "muse-glimmer-1.5:30b",
        title: "Muse Glimmer 1.5 (30B)",
        note: "Strongest local model for coding, hints, and summaries.",
        ram_label: "32 GB RAM",
        download_bytes: 19_234_564_765,
        min_ram_bytes: 30 * GIB,
        min_disk_bytes: 24 * GIB,
    },
    CuratedModel {
        id: "qwen3.5:9b",
        title: "Qwen 3.5 (9B)",
        note: "Compact local model for 16 GB machines.",
        ram_label: "16 GB RAM",
        download_bytes: 6_550_825_550,
        min_ram_bytes: 14 * GIB,
        min_disk_bytes: 11 * GIB,
    },
    CuratedModel {
        id: "qwen3.5:4b",
        title: "Qwen 3.5 (4B)",
        note: "Small local model for 8 GB machines.",
        ram_label: "8 GB RAM",
        download_bytes: 3_324_173_934,
        min_ram_bytes: 7 * GIB,
        min_disk_bytes: 8 * GIB,
    },
];

pub fn curated(id: &str) -> Option<&'static CuratedModel> {
    CURATED.iter().find(|model| model.id == id)
}

pub fn fits_ram(model: &CuratedModel, ram_bytes: Option<u64>) -> Option<bool> {
    ram_bytes.map(|ram| ram >= model.min_ram_bytes)
}

pub fn fits_disk(model: &CuratedModel, free_disk_bytes: Option<u64>) -> Option<bool> {
    free_disk_bytes.map(|free| free >= model.min_disk_bytes)
}

/// Follow the setup order. When memory is unknown, cap the recommendation at
/// the 16 GB tier even if a larger model joins the list.
pub fn recommended(
    ram_bytes: Option<u64>,
    free_disk_bytes: Option<u64>,
) -> Option<&'static CuratedModel> {
    let ram = ram_bytes.unwrap_or(16 * GIB);
    CURATED.iter().find(|model| {
        ram >= model.min_ram_bytes && fits_disk(model, free_disk_bytes) != Some(false)
    })
}

/// Minimum free disk space required before pulling `tag`.
pub fn required_disk_bytes(tag: &str) -> u64 {
    curated(tag).map_or(DISK_RESERVE_BYTES, |model| {
        model
            .min_disk_bytes
            .max(model.download_bytes.saturating_add(DISK_RESERVE_BYTES))
    })
}

/// Format byte counts using decimal gigabytes or megabytes to match Ollama's pull progress.
pub fn format_gb(bytes: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    if bytes >= 100_000_000 {
        format!("{:.1} GB", bytes as f64 / GB)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / MB)
    } else if bytes > 0 {
        "<1 MB".into()
    } else {
        "0 GB".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        // [settings.first-run] The offer must pass the same disk check as the pull.
        #[test]
        fn the_first_offer_fits_setup(
            ram in proptest::option::of(0..64 * GIB),
            free in proptest::option::of(0..48 * GIB),
        ) {
            let expected = CURATED.iter().find(|model| {
                fits_ram(model, Some(ram.unwrap_or(16 * GIB))) == Some(true)
                    && free.is_none_or(|available| available >= required_disk_bytes(model.id))
            });
            prop_assert_eq!(recommended(ram, free), expected);
        }
    }

    #[test]
    fn curated_recommendations_match_memory_and_disk_tiers() {
        for model in CURATED {
            assert!(model.min_disk_bytes >= model.download_bytes + DISK_RESERVE_BYTES);
            assert_eq!(required_disk_bytes(model.id), model.min_disk_bytes);
            assert_eq!(fits_ram(&model, None), None);
            assert_eq!(fits_disk(&model, None), None);
            let at_limit = (Some(model.min_ram_bytes), Some(model.min_disk_bytes));
            assert_eq!(recommended(at_limit.0, at_limit.1), Some(&model));
            assert_ne!(
                recommended(Some(model.min_ram_bytes - 1), at_limit.1),
                Some(&model)
            );
            assert_ne!(
                recommended(at_limit.0, Some(model.min_disk_bytes - 1)),
                Some(&model)
            );
        }
        assert_eq!(
            recommended(Some(32 * GIB), Some(40 * GIB)).unwrap().id,
            "muse-glimmer-1.5:30b"
        );
        assert_eq!(
            recommended(Some(31 * GIB), Some(40 * GIB)).unwrap().id,
            "muse-glimmer-1.5:30b"
        );
        assert_eq!(
            recommended(Some(24 * GIB), Some(40 * GIB)).unwrap().id,
            "qwen3.5:9b"
        );
        assert_eq!(
            recommended(Some(16 * GIB), Some(40 * GIB)).unwrap().id,
            "qwen3.5:9b"
        );
        assert_eq!(
            recommended(Some(8 * GIB), Some(40 * GIB)).unwrap().id,
            "qwen3.5:4b"
        );
        assert_eq!(recommended(Some(4 * GIB), Some(40 * GIB)), None);
        // Tight disk downgrades from 30B to 9B or 4B on a 32 GB host.
        assert_eq!(
            recommended(Some(32 * GIB), Some(15 * GIB)).unwrap().id,
            "qwen3.5:9b"
        );
        assert_eq!(
            recommended(Some(32 * GIB), Some(10 * GIB)).unwrap().id,
            "qwen3.5:4b"
        );
        assert_eq!(
            recommended(Some(32 * GIB), Some(8 * GIB)).unwrap().id,
            "qwen3.5:4b"
        );
        assert_eq!(recommended(Some(32 * GIB), Some(7 * GIB)), None);
        assert_eq!(recommended(Some(32 * GIB), Some(3 * GIB)), None);
        // Unknown RAM falls back to 9B when disk allows.
        assert_eq!(recommended(None, Some(20 * GIB)).unwrap().id, "qwen3.5:9b");
        assert_eq!(recommended(None, Some(8 * GIB)).unwrap().id, "qwen3.5:4b");
        assert_eq!(required_disk_bytes("muse-glimmer-1.5:30b"), 24 * GIB);
        assert_eq!(required_disk_bytes("qwen3.5:9b"), 11 * GIB);
        assert_eq!(required_disk_bytes("qwen3.5:4b"), 8 * GIB);
        assert_eq!(required_disk_bytes("custom:7b"), DISK_RESERVE_BYTES);
        assert_eq!(format_gb(19_234_564_765), "19.2 GB");
        assert_eq!(format_gb(6_550_825_550), "6.6 GB");
        assert_eq!(format_gb(3_324_173_934), "3.3 GB");
        assert_eq!(format_gb(50_000_000), "50 MB");
        assert_eq!(format_gb(0), "0 GB");
    }
}
