// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Public, offline workflow references. No host session or plugin is created by this module.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::OnceLock};

const CATALOG: &str = include_str!("../../../specs/ui/workflows/catalog.json");
const WEB: &str = "https://vapor.town/workflows/";
const APP: &str = "vapor://workflows/";

#[derive(Debug, Deserialize, Serialize)]
pub struct Step {
    pub id: String,
    pub label: String,
    pub details: Vec<(String, String)>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Example {
    pub id: String,
    pub observations: Vec<(String, String)>,
    pub outcomes: BTreeMap<String, String>,
}

impl Example {
    /// An unobserved intermediate state is unknown. The final fixture supplies its declared outcomes.
    pub fn state(&self, step: &str, position: usize) -> Option<&str> {
        let count = position.min(self.observations.len());
        self.observations[..count]
            .iter()
            .find(|(id, _)| id == step)
            .map(|(_, status)| status.as_str())
            .or_else(|| {
                (count == self.observations.len())
                    .then(|| self.outcomes.get(step).map(String::as_str))
                    .flatten()
            })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Edge {
    pub source: String,
    pub target: String,
    pub condition: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Workflow {
    pub id: String,
    pub slug: String,
    pub revision: String,
    pub title: String,
    pub steps: Vec<Step>,
    pub edges: Vec<Edge>,
    pub examples: Vec<Example>,
}

impl Workflow {
    pub fn link(&self, index: usize) -> Option<String> {
        let step = self.steps.get(index)?;
        Some(format!(
            "{WEB}{}?rev={}#step-{}",
            self.slug, self.revision, step.id
        ))
    }
}

pub fn catalog() -> &'static [Workflow] {
    static INDEX: OnceLock<Vec<Workflow>> = OnceLock::new();
    INDEX.get_or_init(|| serde_json::from_str(CATALOG).expect("verified public workflow catalog"))
}

#[derive(Serialize)]
pub struct Selection {
    pub workflow: &'static Workflow,
    pub index: usize,
}

fn reference(link: &str) -> Option<(&str, &str, &str)> {
    let valid_id = |id: &str| {
        (1..=48).contains(&id.len())
            && id.as_bytes()[0].is_ascii_lowercase()
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if link.len() > 256 {
        return None;
    }
    let address = link.strip_prefix(WEB).or_else(|| link.strip_prefix(APP))?;
    let (slug, rest) = address.split_once("?rev=")?;
    let (revision, step) = rest.split_once("#step-")?;
    (valid_id(slug)
        && valid_id(step)
        && revision.len() == 64
        && revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some((slug, revision, step))
}

impl Selection {
    /// Only a canonical reference to the exact bundled package revision resolves.
    pub fn open(link: &str) -> Option<Self> {
        let (slug, revision, step_id) = reference(link)?;
        let workflow = catalog()
            .iter()
            .find(|w| w.slug == slug && w.revision == revision)?;
        let index = workflow.steps.iter().position(|s| s.id == step_id)?;
        Some(Self { workflow, index })
    }
}

/// Recognize public links in a bounded Forum post or Mission brief, including a retired revision.
pub fn links(text: &str) -> Vec<String> {
    if text.len() > 32 * 1024 {
        return Vec::new();
    }
    let mut links = Vec::new();
    let separator = |ch: char| ch.is_whitespace() || "<>()[]\"'".contains(ch);
    for token in text.split(separator) {
        let link = token.trim_end_matches(['.', ',', ';', '!']);
        if reference(link).is_some() && !links.iter().any(|s| s == link) {
            links.push(link.to_owned());
            if links.len() == 8 {
                break;
            }
        }
    }
    links
}

#[cfg(feature = "surface")]
#[uniffi::export]
pub fn public_workflow_links(text: String) -> Vec<String> {
    links(&text)
}

/// Return the selected public step and the package's bounded outline for SwiftUI.
/// The link cannot select a file, query the network, or identify a private run.
#[cfg(feature = "surface")]
#[uniffi::export]
pub fn public_workflow_step(link: String) -> Option<Vec<u8>> {
    serde_json::to_vec(&Selection::open(&link)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_select_one_revision_and_never_substitute_a_neighbor() {
        for workflow in catalog() {
            for (i, step) in workflow.steps.iter().enumerate() {
                let link = workflow.link(i).unwrap();
                let selected = Selection::open(&link).unwrap();
                assert_eq!(selected.workflow.id, workflow.id);
                assert_eq!(selected.workflow.steps[selected.index].id, step.id);
                let native = link.replacen(WEB, APP, 1);
                assert_eq!(Selection::open(&native).unwrap().index, i);
                for other in [
                    link.replace(&workflow.revision, &"0".repeat(64)),
                    format!("{link}-unknown"),
                    link.replace("vapor.town/", "vapor.town.example/"),
                    link.replace("/workflows/", "/systems/"),
                    link.replace("?rev=", "?project=private&rev="),
                ] {
                    assert!(Selection::open(&other).is_none());
                }
            }
        }
    }

    #[test]
    fn public_links_preserve_stale_references_and_drop_unrelated_query_data() {
        let w = &catalog()[0];
        let link = w.link(0).unwrap();
        let stale = link.replace(&w.revision, &"1".repeat(64));
        let text = format!("[Read the guide]({link}). {stale} Use {link}, or {link}?private=x");
        assert_eq!(links(&text), [link, stale]);
        assert!(links(&"x".repeat(32769)).is_empty());
    }

    #[test]
    fn scrub_exposes_only_observations_available_at_that_point() {
        let package = catalog()
            .iter()
            .find(|w| w.slug == "review-a-change")
            .unwrap();
        let failed = package
            .examples
            .iter()
            .find(|e| e.id == "test-fails")
            .unwrap();
        assert_eq!(failed.state("summarize", 0), None);
        assert_eq!(failed.state("build", 1), Some("ok"));
        assert_eq!(failed.state("tests", 1), None);
        assert_eq!(failed.state("tests", 2), Some("failed"));
        assert_eq!(failed.state("summarize", 2), Some("skipped"));
        assert_eq!(failed.state("review", 2), Some("ready"));
    }
}
