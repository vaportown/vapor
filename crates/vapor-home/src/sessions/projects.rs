// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A badge describes the work. Opening a session always uses its ID and original folder.

use super::Sessions;
use crate::{names, run::Event, tiles};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc::Sender};
use vapor_proto::home::{Home, Session};

#[derive(Debug, Default)]
pub(crate) struct Projects {
    local: Arc<OnceLock<HashSet<String>>>,
}

impl Sessions {
    /// Read the names once, outside the drawing loop. A slow mount must not delay startup or exit.
    pub(crate) fn reading(src: PathBuf, wake: Sender<Event>) -> Self {
        let sessions = Self::default();
        let local = sessions.projects.local.clone();
        let _ = std::thread::Builder::new().spawn(move || {
            let names = directories(&src);
            if !names.is_empty() {
                let _ = local.set(names);
                let _ = wake.send(Event::Learned);
            }
        });
        sessions
    }
}

/// Immediate directories only. A common stem of sibling worktrees also counts, so a
/// title can say "Orchard" when the checkouts are orchard-ios and orchard-web.
/// A numbered name such as studio2 also stands on its own in studio2-mac.
fn directories(src: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut stems = HashSet::new();
    let Ok(entries) = src.read_dir() else {
        return names;
    };
    for entry in entries.take(4096).flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = name.to_ascii_lowercase();
        if let Some((stem, _)) = name.split_once('-')
            && (stem.contains(|c: char| c.is_ascii_digit()) || !stems.insert(stem.to_owned()))
        {
            names.insert(stem.to_owned());
        }
        names.insert(name);
    }
    names
}

impl Projects {
    /// Match whole names, including dots, before shortening the title. A comparison of two
    /// projects doesn't tell us which one the session works on. Live output can mention
    /// dependencies or other sessions, so it never changes this decision.
    pub(crate) fn name<'a>(&'a self, s: &'a Session, home: &'a Home) -> Option<&'a str> {
        let folder = tiles::project_name(s);
        let mut found: Option<&str> = None;
        let title = s.title.trim();
        let word = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
        // A person can name a pane "[project] task" even before the first checkout.
        if let Some((tag, _)) = title.strip_prefix('[').and_then(|t| t.split_once(']'))
            && tag.starts_with(char::is_alphanumeric)
            && tag.chars().all(word)
        {
            return Some(tag);
        }
        if let Some(repo) = s.repository.as_deref().filter(|repo| !repo.is_empty()) {
            return Some(repo);
        }
        for part in title.split(|c| !word(c)) {
            let part = part.trim_end_matches('.');
            // Skip short words and bare version numbers.
            if part.len() < 4 || !part.starts_with(char::is_alphabetic) {
                continue;
            }
            let local = || {
                self.local
                    .get()?
                    .get(&part.to_ascii_lowercase())
                    .map(String::as_str)
            };
            let mut recent = home.choices.folders.iter().map(|p| names::last(p));
            let known = recent.find(|n| n.eq_ignore_ascii_case(part)).or_else(local);
            let candidate = folder.filter(|n| n.eq_ignore_ascii_case(part)).or(known);
            if let Some(name) = candidate {
                if found.is_some_and(|old| !old.eq_ignore_ascii_case(name)) {
                    return folder;
                }
                found = Some(name);
            }
        }
        found.or(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample;

    // [sessions.chapters]
    #[test]
    fn a_title_can_name_a_checkout_a_family_of_worktrees_or_a_pane() {
        let root = tempfile::tempdir().unwrap();
        for name in [
            "orchard-ios",
            "orchard-web",
            "lake.page",
            "studio2-mac",
            ".private",
            "only-one",
        ] {
            std::fs::create_dir(root.path().join(name)).unwrap();
        }
        let (wake, done) = std::sync::mpsc::channel();
        let sessions = Sessions::reading(root.path().into(), wake);
        assert!(matches!(done.recv(), Ok(Event::Learned)));
        let home = sample::busy();
        let mut s = home.sessions[0].clone();
        s.folder = "/src/desk".into();
        for (title, expected) in [
            ("Work on Orchard, please", "orchard"),
            ("Improve lake.page.", "lake.page"),
            ("Start Studio2", "studio2"),
            ("[oak] Port to orchard-ios", "oak"),
            ("Compare orchard and lake.page", "desk"),
            ("Check desk against orchard", "desk"),
            ("only partial matches: orchards, lake.page.rs", "desk"),
            ("[bad\x1b] Keep the title", "desk"),
            ("[../elsewhere] Check .private", "desk"),
        ] {
            s.title = title.into();
            assert_eq!(sessions.projects.name(&s, &home), Some(expected), "{title}");
        }
        assert!(directories(&root.path().join("missing")).is_empty());
    }

    // [sessions.chapters]
    #[test]
    fn session_column_prefers_the_repository_but_respects_a_named_badge() {
        let mut home = sample::busy();
        home.choices.folders.push("/src/library".into());
        let mut s = home.sessions[0].clone();
        s.title = "Upgrade library".into();
        s.folder = "/work/temporary/src".into();
        let projects = Projects::default();
        assert_eq!(projects.name(&s, &home), Some("library"));
        s.repository = Some("orchard".into());
        assert_eq!(projects.name(&s, &home), Some("orchard"));
        s.title = "[docs] Upgrade library".into();
        assert_eq!(projects.name(&s, &home), Some("docs"));
    }
}
