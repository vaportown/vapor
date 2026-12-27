// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Match the draft locally. Never send draft text or the prompt history to a service.

use crate::{files, history::History, run::Event};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc::Sender};
use std::time::{Duration, Instant};
use vapor_core::project::Index;
use vapor_proto::home::ProjectMatch;

const FRESH: Duration = Duration::from_secs(300);
const FIRST_RETRY: Duration = Duration::from_secs(15);

#[derive(Default, Clone, Copy)]
enum Scan {
    #[default]
    Needed,
    Reading {
        deadline: Instant,
    },
    Ready {
        expires: Instant,
    },
}

#[derive(Default, Clone)]
pub(crate) struct Catalog {
    wake: Option<Sender<Event>>,
    projects: Vec<ProjectMatch>,
    scan: Scan,
    backoff: Duration,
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

// Rebuild from names so removed files leave no evidence. A missing checkout
// could share a word with any other checkout, invalidating its apparent match.
fn scan(
    roots: &[ProjectMatch],
    mut read: impl FnMut(&ProjectMatch, &mut Index) -> bool,
) -> Option<Index> {
    let mut index = Index::new(roots.iter().map(|p| name(p).to_owned()));
    for project in roots {
        if !read(project, &mut index) {
            return None;
        }
    }
    Some(index)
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
            self.scan = Scan::Needed;
            self.backoff = Duration::ZERO;
        }
    }

    // A failed spawn and a stalled reader both leave the same deadline.
    fn begin(&mut self, now: Instant) -> Instant {
        let deadline = now + Duration::from_secs(12);
        self.scan = Scan::Reading { deadline };
        self.backoff = (self.backoff * 2).clamp(FIRST_RETRY, FRESH);
        self.pending = Arc::default();
        deadline
    }

    pub(crate) fn refresh(&mut self, history: &History, projects: &[ProjectMatch]) {
        self.refresh_at(history, projects, Instant::now());
    }

    fn refresh_at(&mut self, history: &History, projects: &[ProjectMatch], now: Instant) {
        self.names(projects);
        if matches!(self.scan, Scan::Needed)
            && let Some(wake) = self.wake.clone()
            && !projects.is_empty()
        {
            let deadline = self.begin(now);
            let slot = Arc::downgrade(&self.pending);
            let roots = self.projects.clone();
            let _ = std::thread::Builder::new()
                .name("project-files".into())
                .spawn(move || {
                    let complete = scan(&roots, |project, index| {
                        let folder = Path::new(&project.folder);
                        slot.strong_count() > 0
                            && Instant::now() < deadline
                            && vapor_os::paths::checkout_identity(folder).as_ref()
                                == Some(&project.identity)
                            && files::tracked(
                                folder,
                                deadline.min(Instant::now() + Duration::from_secs(2)),
                                |path| index.add_path(name(project), path),
                            )
                    });
                    if let Some(index) = complete
                        && let Some(slot) = slot.upgrade()
                    {
                        *slot.lock().unwrap() = Some(index);
                        let _ = wake.send(Event::Learned);
                    }
                });
        } else if let Scan::Reading { deadline } = self.scan
            && now < deadline
            && let Some(index) = self.pending.lock().unwrap().take()
        {
            self.scan = Scan::Ready {
                expires: now + FRESH,
            };
            self.backoff = Duration::ZERO;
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
        self.resolve_at(text, Instant::now())
    }

    fn resolve_at(&mut self, text: &str, now: Instant) -> Option<ProjectMatch> {
        // Only a draft schedules a retry. The screen starts the reader
        // when it handles the wake, outside the key handler.
        let due = match self.scan {
            Scan::Needed => false,
            Scan::Reading { deadline } => now >= deadline + self.backoff,
            Scan::Ready { expires } => now >= expires,
        };
        if due {
            self.scan = Scan::Needed;
            self.last = None;
            if let Some(wake) = &self.wake {
                let _ = wake.send(Event::Learned);
            }
        }
        if let Some((draft, found)) = &self.last
            && draft == text
        {
            return found.clone();
        }
        let target = match self.scan {
            Scan::Ready { .. } => self.index.find(text),
            Scan::Needed | Scan::Reading { .. } => self.index.named(text),
        };
        let found = target
            .and_then(|target| self.projects.iter().find(|p| name(p) == target))
            .cloned();
        self.last = (text.len() <= 8192).then(|| (text.to_owned(), found.clone()));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete() -> Index {
        let mut index = Index::new(["orchard.test".into()]);
        index.add_path("orchard.test", "plum/blossom.png");
        index
    }

    // [prompt.choice]
    #[test]
    fn failure_after_reading_one_checkout_discards_the_whole_scan() {
        let mut roots = Catalog::fixture("/src/orchard.test").projects;
        roots.extend(Catalog::fixture("/src/willow.test").projects);
        let result = scan(&roots, |project, index| {
            index.add_path(name(project), "plum/blossom.png");
            name(project) == "orchard.test"
        });
        assert!(result.is_none());
    }

    // [prompt.choice] A failed scan must not disable matching for this screen.
    #[test]
    fn a_retry_needs_a_draft_and_waits_longer_after_repeated_failures() {
        let mut catalog = Catalog::fixture("/src/orchard.test");
        let (wake, events) = std::sync::mpsc::channel();
        let projects = catalog.projects.clone();
        let history = History::default();
        let mut now = Instant::now();
        catalog.wake = Some(wake);
        for delay in [15, 30, 60, 120, 240, 300, 300] {
            let deadline = catalog.begin(now);
            now = deadline + Duration::from_secs(delay);
            assert!(
                catalog
                    .resolve_at("plum", now - Duration::from_secs(1))
                    .is_none()
            );
            assert!(events.try_recv().is_err());
            catalog.refresh_at(&history, &projects, now);
            assert!(events.try_recv().is_err());
            assert!(catalog.resolve_at("plum blossom", now).is_none());
            assert!(catalog.resolve_at("plum blossom", now).is_none());
            assert!(matches!(events.try_recv(), Ok(Event::Learned)));
            assert!(events.try_recv().is_err());
        }
    }

    // [prompt.choice] An expired result must never replace the latest complete index.
    #[test]
    fn expired_or_withdrawn_indexes_cannot_influence_a_draft() {
        let mut history = History::default();
        history.started("Fix orchard.test plum selector");
        let mut catalog = Catalog::fixture("/src/orchard.test");
        let projects = catalog.projects.clone();
        let late = catalog.begin(Instant::now());
        *catalog.pending.lock().unwrap() = Some(complete());
        catalog.refresh_at(&history, &projects, late);
        assert!(catalog.resolve_at("plum blossom", late).is_none());
        let now = late + Duration::from_secs(15);
        assert!(catalog.resolve_at("plum blossom", now).is_none());
        catalog.begin(now);
        *catalog.pending.lock().unwrap() = Some(complete());
        catalog.refresh_at(&history, &projects, now);
        assert_eq!(
            catalog.resolve_at("plum blossom", now),
            Some(projects[0].clone())
        );
        assert!(catalog.backoff.is_zero());
        let stale = now + FRESH;
        assert!(catalog.resolve_at("plum blossom", stale).is_none());
        assert_eq!(
            catalog.resolve_at("fix orchard.test", stale),
            Some(projects[0].clone())
        );

        catalog.begin(stale);
        let previous = catalog.pending.clone();
        catalog.refresh_at(&history, &[], stale);
        *previous.lock().unwrap() = Some(complete());
        catalog.refresh_at(&history, &[], stale);
        assert!(catalog.resolve_at("fix orchard.test", stale).is_none());
    }
}
