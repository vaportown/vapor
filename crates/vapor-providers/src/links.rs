// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where a path leads on this computer's disk, for the rules of automatic approval.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use vapor_core::approval::Links;

/// Where other disks and servers appear. One that doesn't answer would hold up the session that
/// waits for this, so a path is followed only this far.
const AWAY: [&str; 6] = [
    "/volumes",
    "/network",
    "/net",
    "/mnt",
    "/media",
    "/run/media",
];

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
        let real = walk(path)?;
        let own = self.own.iter().find_map(|(folder, name)| {
            let real = lower(&real);
            let rest = real.strip_prefix(lower(folder)).ok()?;
            Some(Path::new(name).join(rest))
        });
        let real = own.unwrap_or(real);
        (real != path).then(|| real.to_string_lossy().into_owned())
    }
}

/// A Mac opens a path in any case.
fn lower(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

/// The path without links. What doesn't exist so far keeps its name.
fn walk(path: &Path) -> Option<PathBuf> {
    let parts = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let (mut real, mut left, mut links) = (PathBuf::new(), parts(path), 0);
    while let Some(part) = left.pop() {
        if part == Component::ParentDir.as_os_str() {
            real.pop();
            continue;
        }
        real.push(part);
        if AWAY.iter().any(|away| lower(&real) == Path::new(away)) {
            break;
        }
        if let Ok(target) = real.read_link() {
            links += 1;
            if links > 40 {
                return None;
            }
            real.pop();
            left.extend(parts(&target));
        }
    }
    real.extend(left.into_iter().rev());
    Some(real)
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
            (at("moved/settings"), "work/settings"),
            ("../moved/../moved".into(), "work/all"),
            (at(".ssh/id_rsa"), "work/notes.txt"),
            (at("work/src"), "work/code"),
            ("circle".into(), "work/circle"),
            ("/Volumes/away".into(), "work/away"),
        ] {
            symlink(&place, &at(link)).unwrap();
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
            (Command, "cat code/lib.rs new/file.txt circle/x away/../y"),
            (Command, "all/data/versions/1/vapor report done"),
            (Edit, "Edit file: code/lib.rs"),
        ] {
            assert_eq!(hard_floor_with(kind, request, &facts), None, "{request}");
        }
        for cwd in ["work/settings", "MOVED/Settings"] {
            let cwd = at(cwd);
            let cwd = cwd.to_str().unwrap();
            let inside = FloorFacts { cwd, ..facts };
            assert!(hard_floor_with(Command, "ls", &inside).is_some(), "{cwd}");
        }
    }
}
