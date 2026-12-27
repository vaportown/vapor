// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! cargo run --release -p vapor-core --example project_replay
//! Add `-- cases.json` to score a separate JSON array of drafts instead.
//! Each row supplies checkout names, a draft, and two scoring labels.
//! `[{"roots":["orchard"],"prompt":"Fix Orchard","target":"orchard","group":"direct"}]`
//! Set target to an exact entry in roots or null to stay put. Each draft starts in an unrelated
//! folder. The file report prints group names and aggregate scores.
//!
//! An unwanted move changes folders when the draft should stay put. A wrong
//! move selects a different folder from the intended destination. Precision
//! divides correct moves by all moves. Recall divides them by intended moves.

use serde::Deserialize;
use std::{collections::BTreeMap, env, fs, hint::black_box, path::Path, time::Instant};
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

// Match the terminal's history labels. A draft being scored never enters history.
fn learn(index: &mut Index, prompt: &str) {
    if let Some(name) = index.named(prompt).map(String::from) {
        index.add_history(&name, prompt);
    }
}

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
    let mut history = Vec::new();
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
        history.push(format!("Update {name} with the new {item}"));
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
    for prompt in history {
        learn(&mut index, &prompt);
    }
    (index, cases)
}

#[derive(Default)]
struct Score {
    correct: usize,
    missed: usize,
    unwanted: usize,
    wrong: usize,
    held: usize,
}

impl Score {
    fn record(&mut self, found: Option<&str>, target: Option<&str>) {
        match (found, target) {
            (None, None) => self.held += 1,
            (Some(_), None) => self.unwanted += 1,
            (None, Some(_)) => self.missed += 1,
            (Some(a), Some(b)) if a == b => self.correct += 1,
            (Some(_), Some(_)) => self.wrong += 1,
        }
    }

    fn print(&self, label: &str) {
        let Self {
            correct,
            missed,
            unwanted,
            wrong,
            held,
        } = *self;
        let rate = |n| {
            if n == 0 {
                String::from("n/a (0/0)")
            } else {
                format!("{:.1}% ({correct}/{n})", 100.0 * correct as f64 / n as f64)
            }
        };
        let moves = correct + unwanted + wrong;
        let intended = correct + missed + wrong;
        println!(
            "{label}  n={}  correct={correct}  missed={missed}  unwanted={unwanted}  wrong={wrong}  held={held}  precision={}  recall={}",
            moves + missed + held,
            rate(moves),
            rate(intended)
        );
    }
}

#[derive(Default)]
struct Report {
    total: Score,
    groups: BTreeMap<String, Score>,
}

impl Report {
    fn record(&mut self, group: &str, found: Option<&str>, target: Option<&str>) {
        self.total.record(found, target);
        self.groups
            .entry(group.to_owned())
            .or_default()
            .record(found, target);
    }

    fn print(&self, label: &str) {
        self.total.print(label);
        for (group, score) in &self.groups {
            score.print(&format!("  {group:?}"));
        }
    }
}

// [prompt.choice] These prompts stress ambiguous names, references, and
// competing context. Their mix does not estimate use in the field.
fn prompts() -> Report {
    #[derive(Deserialize)]
    struct Catalog {
        names: Vec<String>,
        #[serde(default)]
        files: BTreeMap<String, Vec<String>>,
        #[serde(default)]
        history: Vec<String>,
        groups: BTreeMap<String, Vec<(String, Option<String>)>>,
    }
    let catalogs: Vec<Catalog> =
        serde_json::from_str(include_str!("project_replay/prompts.json")).unwrap();
    let mut report = Report::default();
    for catalog in catalogs {
        let mut index = Index::new(catalog.names);
        for (name, paths) in catalog.files {
            for path in paths {
                index.add_path(&name, &path);
            }
        }
        for prompt in catalog.history {
            learn(&mut index, &prompt);
        }
        for (group, drafts) in catalog.groups {
            for (prompt, target) in drafts {
                report.record(&group, index.find(&prompt), target.as_deref());
            }
        }
    }
    report
}

// [prompt.choice] Keep the stress set in the workspace test run. Reject
// both unsafe moves and a strategy that stays put on every request.
#[test]
fn ambiguous_requests_cannot_trade_wrong_moves_for_coverage() {
    let report = prompts();
    let score = report.total;
    assert_eq!(score.wrong + score.unwanted, 0);
    assert_eq!(score.held, 126);
    assert_eq!(score.correct + score.missed, 65);
    assert!(score.correct >= 50);
}

fn from_file(path: &Path) -> Result<(), &'static str> {
    #[derive(Deserialize)]
    struct Draft {
        roots: Vec<String>,
        prompt: String,
        // A missing label must not silently become an intended abstention.
        #[serde(deserialize_with = "Option::deserialize")]
        target: Option<String>,
        group: String,
    }
    fn name(root: &str) -> &str {
        Path::new(root)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    }
    let input = fs::read(path)
        .map_err(|_| "Cannot read the draft file. Check its path and permissions.")?;
    let drafts: Vec<Draft> = serde_json::from_slice(&input)
        .map_err(|_| "Expected a JSON array of drafts with roots, prompt, target, and group.")?;
    let mut report = Report::default();
    for draft in drafts {
        if draft
            .target
            .as_ref()
            .is_some_and(|target| !draft.roots.contains(target))
        {
            return Err("Each target must match a root in the same draft or be null.");
        }
        let index = Index::new(draft.roots.iter().map(|root| name(root).to_owned()));
        let found = index.find(&draft.prompt);
        report.record(&draft.group, found, draft.target.as_deref().map(name));
    }
    report.print("File");
    Ok(())
}

fn patterns() {
    let start = Instant::now();
    let (index, cases) = workload();
    let built = start.elapsed();
    let mut score = Score::default();
    for (text, target) in &cases {
        score.record(index.find(text), *target);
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
    score.print("Patterns");
    println!(
        "Index built in {built:?}. {} lookups, p50 {:?}, p95 {:?}, p99 {:?}",
        times.len(),
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() * 99 / 100]
    );
    assert_eq!(score.wrong + score.unwanted, 0);
    assert_eq!(score.missed, 0);
}

fn main() -> Result<(), &'static str> {
    let mut args = env::args_os().skip(1);
    if let Some(path) = args.next() {
        if args.next().is_some() {
            return Err("Pass one JSON file or omit it to run the synthetic replay.");
        }
        return from_file(Path::new(&path));
    }
    patterns();
    prompts().print("Synthetic drafts");
    Ok(())
}
