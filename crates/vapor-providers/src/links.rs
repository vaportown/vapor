// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where a path leads on this computer's disk, for the rules of automatic approval.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use vapor_core::approval::Links;

/// One request is read in many ways, so this remembers each answer. Make one per request.
#[derive(Debug)]
pub struct Disk {
    /// Where Vapor's folders really are, each with its usual name.
    own: Vec<(PathBuf, &'static str)>,
    known: Mutex<HashMap<String, Option<String>>>,
}

impl Default for Disk {
    /// The disk with Vapor's folders as this process has them.
    fn default() -> Self {
        let own = vapor_os::paths::Folders::current();
        Self::with(own.map(|own| (own.config, own.data)))
    }
}

impl Disk {
    fn with(own: Option<(PathBuf, PathBuf)>) -> Self {
        let own = own
            .into_iter()
            .flat_map(|(config, data)| [(config, "/.config/vapor"), (data, "/.local/share/vapor")]);
        let own = own.filter_map(|(folder, name)| Some((folder.canonicalize().ok()?, name)));
        Self {
            own: own.collect(),
            known: Mutex::default(),
        }
    }

    fn look(&self, path: &Path) -> Option<String> {
        // What doesn't exist so far counts as a part of the nearest folder that does.
        let real = path.ancestors().find_map(|at| {
            let rest = path.strip_prefix(at).ok()?;
            Some(at.canonicalize().ok()?.join(rest))
        })?;
        let own = self.own.iter().find_map(|(folder, name)| {
            let rest = real.strip_prefix(folder).ok()?;
            Some(Path::new(name).join(rest))
        });
        let real = own.unwrap_or(real);
        (real != path).then(|| real.to_string_lossy().into_owned())
    }
}

impl Links for Disk {
    fn follow(&self, path: &str) -> Option<String> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let look = || self.look(Path::new(path));
        known.entry(path.into()).or_insert_with(look).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use vapor_core::approval::{FloorFacts, hard_floor_with};
    use vapor_os::update::symlink;
    use vapor_proto::ApprovalActionKind::{Command, Edit, Tool};

    #[test]
    fn a_link_to_a_private_place_is_as_private_as_the_place() {
        let home = tempfile::tempdir().unwrap();
        let at = |path: &str| home.path().join(path);
        for folder in ["moved/settings", "moved/data/versions", ".ssh", "work/src"] {
            fs::create_dir_all(at(folder)).unwrap();
        }
        fs::write(at(".ssh/id_rsa"), "").unwrap();
        for (place, link) in [
            ("moved/settings", "work/settings"),
            ("moved", "work/all"),
            (".ssh/id_rsa", "work/notes.txt"),
            ("work/src", "work/code"),
        ] {
            symlink(&at(place), &at(link)).unwrap();
        }
        let disk = Disk::with(Some((at("moved/settings"), at("moved/data"))));
        let (cwd, me) = (at("work"), home.path().to_str().unwrap());
        let facts = FloorFacts {
            cwd: cwd.to_str().unwrap(),
            home: Some(me),
            branch: None,
            links: Some(&disk),
        };
        for (kind, request) in [
            (Command, "cat settings/pool.json"),
            (Command, "cat src/../settings/pool.json"),
            (Command, "cd settings && cat pool.json"),
            (Command, "cp notes.md all/settings/approvals.json"),
            (Command, "head all/data/local-token"),
            (Command, "cat ~/moved/data/new.db"),
            (Command, "cat notes.txt"),
            (Edit, "Edit file: settings/approvals.json"),
            (Tool, "Read file: all/data/local-token"),
        ] {
            assert!(
                hard_floor_with(kind, request, &facts).is_some(),
                "{request}"
            );
        }
        for (kind, request) in [
            (Command, "cat code/lib.rs new/file.txt"),
            (Command, "all/data/versions/1/vapor report done"),
            (Edit, "Edit file: code/lib.rs"),
        ] {
            assert_eq!(hard_floor_with(kind, request, &facts), None, "{request}");
        }
    }
}
