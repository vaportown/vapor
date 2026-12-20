// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Published Terminal-Bench results, bundled with the release.
//! The same data can be read by web clients without running Vapor.

use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

const JSON: &str = include_str!("terminal-bench.json");

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub version: String,
    pub agent: String,
    pub agent_version: Option<String>,
    pub effort: String,
    /// Percent of scored trials passed.
    pub accuracy: f64,
    /// Half width of the 95% confidence interval, in percentage points.
    pub ci95: f64,
    pub trials: Option<u16>,
    pub successes: Option<u16>,
    pub submitted_on: String,
    pub source_url: String,
}

impl Run {
    pub fn meets_minimum(&self, percent: u8) -> bool {
        self.accuracy >= f64::from(percent)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenRouterRun {
    id: String,
    revision: String,
    run: Run,
}

#[derive(Deserialize, Serialize)]
pub struct Reference {
    pub name: String,
    pub run: Run,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    pub snapshot_date: String,
    pub source_url: String,
    pub source_revision: String,
    pub license: String,
    pub license_url: String,
    pub attribution: String,
    open_router: Vec<OpenRouterRun>,
    pub hosted_references: Vec<Reference>,
}

impl Snapshot {
    fn default_run(&self, id: &str, revision: &str) -> Option<&Run> {
        self.open_router
            .iter()
            .find(|entry| entry.id == id && entry.revision == revision)
            .map(|entry| &entry.run)
    }
}

pub fn snapshot() -> &'static Snapshot {
    static SNAPSHOT: LazyLock<Snapshot> =
        LazyLock::new(|| serde_json::from_str(JSON).expect("bundled Terminal-Bench snapshot"));
    &SNAPSHOT
}

pub fn default_run(id: &str, revision: &str) -> Option<&'static Run> {
    snapshot().default_run(id, revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::routing::DEFAULTS;

    #[test]
    fn published_results_describe_one_benchmark_version_and_identifiable_runs() {
        let data = snapshot();
        assert_eq!(data.schema_version, 1);
        assert_eq!(data.license, "Apache-2.0");
        for run in data
            .open_router
            .iter()
            .map(|e| &e.run)
            .chain(data.hosted_references.iter().map(|e| &e.run))
        {
            assert_eq!(run.version, data.version);
            assert!(run.source_url.starts_with("https://"));
            assert!((0.0..=100.0).contains(&run.accuracy));
            assert!((0.0..=run.accuracy).contains(&run.ci95));
            match (run.trials, run.successes) {
                (Some(trials), Some(successes)) => {
                    assert_eq!(trials, 330);
                    let accuracy = f64::from(successes) * 100.0 / f64::from(trials);
                    assert!((accuracy - run.accuracy).abs() < 0.01);
                }
                (None, None) => (),
                _ => panic!("incomplete trial counts"),
            }
        }
        for entry in &data.open_router {
            assert_eq!(
                DEFAULTS
                    .iter()
                    .filter(|model| model.id == entry.id && model.canonical == entry.revision)
                    .count(),
                1
            );
            assert_eq!(
                data.open_router
                    .iter()
                    .filter(|row| row.id == entry.id)
                    .count(),
                1
            );
            assert_eq!(entry.run.agent, "Claude Code");
            assert_eq!(entry.run.effort, "max");
            assert!(entry.run.agent_version.is_some());
        }
    }
}
