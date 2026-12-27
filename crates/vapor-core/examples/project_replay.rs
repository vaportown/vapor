// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! cargo run --release -p vapor-core --example project_replay
//! Synthetic workload. Each draft starts in a different checkout. Report
//! misses separately from wrong moves, and measure matching after indexing.

use std::{hint::black_box, time::Instant};
use vapor_core::project::Index;

const PROJECTS: [&str; 8] = [
    "aurora",
    "aurora-app",
    "marigold.test",
    "timberland",
    "bluestone",
    "redwood-studio",
    "museum.test",
    "harbor",
];

type Case = (String, Option<&'static str>);

fn workload() -> (Index, Vec<Case>) {
    let others = ["api", "docs", "test"]
        .into_iter()
        .map(str::to_owned)
        .chain((0..117).map(|id| format!("workspace-{id}")));
    let mut index = Index::new(
        PROJECTS
            .into_iter()
            .map(str::to_owned)
            .chain(others.clone()),
    );
    for name in others {
        for file in 0..650 {
            index.add_path(
                &name,
                &format!("packages/widgets/{file}/translation/settings.rs"),
            );
        }
    }
    let mut cases = Vec::new();
    for (i, (item, detail)) in [
        ("planetarium", "telescope"),
        ("cabinet", "porcelain"),
        ("wintergreen", "pollen"),
        ("parakeet", "feathers"),
        ("avocado", "guacamole"),
        ("violin", "sonata"),
        ("portrait", "watercolor"),
        ("sailboat", "regatta"),
    ]
    .into_iter()
    .enumerate()
    {
        let name = PROJECTS[i];
        index.add_path(name, &format!("images/{item}/{detail}.png"));
        index.add_path(name, "shared/images/gallery.png");
        index.add_history(name, &format!("Update {name} with the new {item}"));
        let other = PROJECTS[(i + 1) % PROJECTS.len()];
        for input in [
            format!("Fix the import error in {name}"),
            format!("{}: Add keyboard shortcuts", name.to_uppercase()),
            format!("/tmp/clipboard.png the text in {name} is too small"),
            format!("Change the {item} picture to show the {detail}"),
            format!(
                "Please fix {name}. When I open the sidebar and select settings the whole window flashes twice."
            ),
        ] {
            cases.push((input, Some(name)));
        }
        for input in [
            format!("Compare {name} to {other}"),
            format!("Use {name} as a reference"),
            format!("Do not edit {name}"),
            format!("Work here and check the link to {name}"),
            format!("> Fix {name}"),
            format!("Fix /tmp/{name}/screenshot.png"),
            format!("Fix {name}-archive"),
            format!("Enlarge the {item} in the gallery"),
            format!("Look at the {detail} again"),
            format!("Add a link to https://{name}/guide"),
            format!("Fix the {name} integration in api"),
            format!("Fix the {name} integration in this app"),
            format!("Change api to call {name}"),
            format!("Update docs to mention {name}"),
            format!("Move the {item} and {detail} into api"),
            format!("Fix the badge linking to {name}"),
            format!("Update the {name} link"),
        ] {
            cases.push((input, None));
        }
    }
    (index, cases)
}

fn main() {
    let start = Instant::now();
    let (index, cases) = workload();
    let built = start.elapsed();
    let (mut correct, mut missed, mut wrong, mut held) = (0, 0, 0, 0);
    for (text, target) in &cases {
        match (index.find(text), target) {
            (None, None) => held += 1,
            (Some(a), Some(b)) if a == *b => correct += 1,
            (None, Some(_)) => missed += 1,
            _ => {
                wrong += 1;
                println!("Wrong move for {text:?}");
            }
        }
    }
    let mut times = Vec::with_capacity(200 * cases.len());
    for _ in 0..200 {
        for (text, _) in &cases {
            let before = Instant::now();
            black_box(index.find(black_box(text)));
            times.push(before.elapsed());
        }
    }
    times.sort_unstable();
    println!(
        "{correct} correct moves, {missed} misses, {wrong} wrong moves, {held} correct abstentions"
    );
    println!(
        "Index built in {built:?}. {} lookups, p50 {:?}, p95 {:?}, p99 {:?}",
        times.len(),
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() * 99 / 100]
    );
    assert_eq!(wrong, 0);
    assert_eq!(missed, 0);
}
