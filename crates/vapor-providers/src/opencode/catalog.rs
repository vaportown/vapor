// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Generate the public suggestions from this revision. Consumers pin the Git
//! revision separately. Availability, cost, and permissions need a local check.

use super::{local, request::Review, routing};
use serde::Serialize;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

// Keep the public fields explicit. A CLI status report also contains private state.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    schema_version: u8,
    paid: Vec<Paid>,
    local: Vec<Local>,
}

#[derive(Serialize)]
struct Paid {
    id: &'static str,
    name: &'static str,
    canonical: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Local {
    id: &'static str,
    title: &'static str,
    ram_label: &'static str,
    min_ram_bytes: u64,
    min_disk_bytes: u64,
    download_bytes: u64,
    tools: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    review_digests: Vec<String>,
}

fn catalog() -> Catalog {
    let paid = routing::REVIEWED
        .iter()
        .map(|row| Paid {
            id: row.id,
            name: row.name,
            canonical: row.canonical,
        })
        .collect();
    let local = local::CURATED
        .iter()
        .map(|row| {
            let digests = local::glimmer_digests(row.id);
            Local {
                id: row.id,
                title: row.title,
                ram_label: row.ram_label,
                min_ram_bytes: row.min_ram_bytes,
                min_disk_bytes: local::required_disk_bytes(row.id),
                download_bytes: row.download_bytes,
                tools: if digests.is_empty() { "read" } else { "review" },
                review_digests: digests.iter().map(|d| format!("sha256:{d}")).collect(),
            }
        })
        .collect();
    Catalog {
        schema_version: 1,
        paid,
        local,
    }
}

// [prompt.models] [settings.first-run]
#[test]
fn public_opencode_models_match_this_revision() {
    let data = catalog();
    let mut ids = BTreeSet::new();
    for row in &data.paid {
        assert!(ids.insert(row.id) && routing::valid_model(row.id));
        assert!(routing::valid_model(row.canonical));
    }
    for row in &data.local {
        assert!(ids.insert(row.id) && local::valid(row.id));
    }
    let contents = serde_json::to_string_pretty(&data).unwrap() + "\n";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/opencode-models.json");
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::write(&path, contents).unwrap();
        return;
    }
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        contents,
        "Review the change, then run UPDATE_FIXTURES=1 cargo test -p vapor-providers public_opencode_models"
    );
}

// [prompt.choice] The published edit guidance applies only to the listed
// builds. A different digest behind the same tag cannot rely on that guidance.
#[test]
fn public_edit_builds_match_the_installed_model_check() {
    let details =
        json!({"capabilities":["completion","tools"],"model_info":{"llama.context_length":16384}});
    for row in catalog().local {
        let review = |digest: &str| {
            local::Installed::parse(
                &json!({"name": row.id, "digest": digest, "size": row.download_bytes}),
            )
            .unwrap()
            .checked(&details)
            .unwrap()
            .review
        };
        assert_eq!(review(&"0".repeat(64)), Review::ReadOnly);
        for digest in row.review_digests {
            assert_eq!(review(&digest), Review::Supervised);
        }
    }
}
