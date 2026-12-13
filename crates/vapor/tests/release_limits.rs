// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep published archive limits tied to the numbers CI enforces.

use std::collections::BTreeSet;

#[test]
fn release_table_matches_the_enforced_limits() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../budgets.json")).unwrap();
    let guide = include_str!("../../../docs/mission-delivery.md");
    let labels = [
        ("x86_64-unknown-linux-gnu", "Linux x86-64 (GNU)"),
        ("x86_64-unknown-linux-musl", "Linux x86-64 (musl)"),
        ("aarch64-unknown-linux-musl", "Linux ARM64 (musl)"),
        ("aarch64-apple-darwin", "Apple silicon Mac"),
    ];
    let targets = config["releaseTargets"].as_object().unwrap();
    assert_eq!(targets.len(), labels.len(), "name each release target");
    let expected: BTreeSet<_> = labels
        .map(|(target, label)| {
            let image = targets[target]["imageMiB"].as_f64().unwrap();
            let total = targets[target]["executablesMiB"].as_f64().unwrap();
            format!("| {label} | {image} | {total} |")
        })
        .into_iter()
        .collect();

    let header = "| Release target | Runtime (MiB) | Runtime and plugin host (MiB) |";
    let mut table = guide.lines().skip_while(|line| *line != header);
    assert_eq!(table.next(), Some(header));
    let rows: Vec<_> = table
        .skip(1)
        .take_while(|line| line.starts_with('|'))
        .collect();
    assert_eq!(rows.len(), labels.len());
    assert_eq!(
        rows.into_iter().map(str::to_owned).collect::<BTreeSet<_>>(),
        expected
    );

    let trail = config["trailExecutableMiB"].as_f64().unwrap();
    assert!(guide.contains(&format!("Trail's separate {trail} MiB limit")));
}
