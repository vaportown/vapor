// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Match the draft locally. Never send draft text or the prompt history to a service.

use crate::{files, history::History, run::Event};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc::Sender};
use std::time::{Duration, Instant};
use vapor_core::project::Index;
use vapor_proto::home::ProjectMatch;

#[derive(Default, Clone)]
pub(crate) struct Catalog {
    wake: Option<Sender<Event>>,
    projects: Vec<ProjectMatch>,
    requested: bool,
    index: Index,
    pending: Arc<Mutex<Option<Index>>>,
    history: Vec<String>,
    last: Option<(String, Option<ProjectMatch>)>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

fn name(project: &ProjectMatch) -> &str {
    Path::new(&project.folder)
        .file_name()
        .and_then(|p| p.to_str())
        .unwrap_or_default()
}

impl Catalog {
    pub(crate) fn new(wake: Sender<Event>) -> Self {
        Self {
            wake: Some(wake),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(folder: &str) -> Self {
        let mut catalog = Self::default();
        catalog.refresh(
            &History::default(),
            &[ProjectMatch {
                folder: folder.into(),
                identity: "fixture".into(),
            }],
        );
        catalog
    }

    // [prompt.choice] A paste and Enter can precede the first feed. Cached
    // names suffice for this, but never launch a Git scan from the key handler.
    pub(crate) fn names(&mut self, projects: &[ProjectMatch]) {
        if projects != self.projects {
            self.projects = projects.to_vec();
            self.index = Index::new(projects.iter().map(|p| name(p).to_owned()));
            self.pending = Arc::default();
            self.history.clear();
            self.last = None;
            self.requested = false;
        }
    }

    // A new slot cancels old work. A late result cannot restore a withdrawn checkout.
    pub(crate) fn refresh(&mut self, history: &History, projects: &[ProjectMatch]) {
        self.names(projects);
        if !self.requested {
            self.requested = true;
            if let Some(wake) = self.wake.clone()
                && !projects.is_empty()
            {
                let slot = Arc::downgrade(&self.pending);
                let roots = self.projects.clone();
                let mut index = self.index.clone();
                let _ = std::thread::Builder::new()
                    .name("project-files".into())
                    .spawn(move || {
                        let deadline = Instant::now() + Duration::from_secs(12);
                        for project in roots {
                            let folder = Path::new(&project.folder);
                            if slot.strong_count() == 0
                                || Instant::now() >= deadline
                                || vapor_os::paths::checkout_identity(folder).as_ref()
                                    != Some(&project.identity)
                                || !files::tracked(
                                    folder,
                                    deadline.min(Instant::now() + Duration::from_secs(2)),
                                    |path| index.add_path(name(&project), path),
                                )
                            {
                                return;
                            }
                        }
                        if let Some(slot) = slot.upgrade() {
                            *slot.lock().unwrap() = Some(index);
                            let _ = wake.send(Event::Learned);
                        }
                    });
            }
        }
        if let Some(index) = self.pending.lock().unwrap().take() {
            self.index = index;
            self.history.clear();
            self.last = None;
        }
        if !projects.is_empty()
            && !history
                .for_projects()
                .eq(self.history.iter().map(String::as_str))
        {
            self.last = None;
            self.history = history.for_projects().map(String::from).collect();
            self.index.clear_history();
            for prompt in &self.history {
                if let Some(name) = self.index.named(prompt).map(String::from) {
                    self.index.add_history(&name, prompt);
                }
            }
        }
    }

    pub(crate) fn named_destination(&self, prompt: &str, folder: Option<&str>) -> bool {
        let Some(target) = self.index.named(prompt) else {
            return false;
        };
        self.projects
            .iter()
            .any(|p| name(p) == target && Some(p.folder.as_str()) == folder)
    }

    pub(crate) fn resolve(&mut self, text: &str) -> Option<ProjectMatch> {
        if let Some((draft, found)) = &self.last
            && draft == text
        {
            return found.clone();
        }
        let found = self
            .index
            .find(text)
            .and_then(|target| self.projects.iter().find(|p| name(p) == target))
            .cloned();
        self.last = (text.len() <= 8192).then(|| (text.to_owned(), found.clone()));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_or_withdrawn_indexes_cannot_influence_a_draft() {
        let mut history = History::default();
        history.started("Fix orchard.test plum selector");
        let mut catalog = Catalog::fixture("/src/orchard.test");
        let projects = catalog.projects.clone();
        catalog.refresh(&history, &projects);
        assert!(catalog.resolve("plum blossom").is_none());
        let mut complete = Index::new(["orchard.test".into()]);
        complete.add_path("orchard.test", "plum/blossom.png");
        *catalog.pending.lock().unwrap() = Some(complete);
        catalog.refresh(&history, &projects);
        assert_eq!(catalog.resolve("plum blossom"), Some(projects[0].clone()));
        let previous = catalog.pending.clone();
        catalog.refresh(&history, &[]);
        *previous.lock().unwrap() = Some(Index::new(["orchard.test".into()]));
        catalog.refresh(&history, &[]);
        assert!(catalog.resolve("fix orchard.test").is_none());
    }
}
