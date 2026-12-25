// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Three letters for each repository in which missions work. All its worktrees have the same.
//! Letters that were given once stay, also when the mission is archived or its folder is gone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use vapor_core::codes::codes;
use vapor_proto::home::Client;
use vapor_store::VaporStore;
use vapor_store::used::Counted;

/// Gives letters to the missions that have none, and to those that moved to another folder.
pub(super) fn keep(db: &VaporStore, missions: &mut [Counted]) -> Result<(), String> {
    let mut given = BTreeMap::<String, String>::new();
    for (_, repository, code) in missions.iter().filter_map(|m| m.code.as_ref()) {
        given.insert(repository.clone(), code.clone());
    }
    for mission in missions {
        let known = mission.code.as_ref();
        if known.is_some_and(|(folder, _, _)| *folder == mission.folder) {
            continue;
        }
        let repository = crate::missions::repository(Path::new(&mission.folder));
        let repository = repository.map_or_else(
            || mission.folder.clone(),
            |path| path.to_string_lossy().into_owned(),
        );
        let code = match given.get(&repository) {
            Some(code) => code.clone(),
            None => new(&given, &repository),
        };
        db.keep_mission_code(&mission.id, &mission.folder, &repository, &code)?;
        given.insert(repository.clone(), code.clone());
        mission.code = Some((mission.folder.clone(), repository, code));
    }
    Ok(())
}

/// The folder's name. The one of `/src/app/.git` is `app`.
fn name(repository: &str) -> &str {
    let mut parts = repository.rsplit('/').filter(|part| !part.is_empty());
    let part = parts.find(|part| !matches!(*part, ".git" | ".bare"));
    let part = part.unwrap_or(repository);
    part.strip_suffix(".git").unwrap_or(part)
}

/// Letters for a repository that nobody else has.
fn new(given: &BTreeMap<String, String>, repository: &str) -> String {
    let taken: BTreeSet<_> = given.values().map(String::as_str).collect();
    let all = given.keys().map(String::as_str).chain([repository]);
    let all = codes(all.map(|at| (Client::Claude, at, name(at))));
    let free = |code: &&String| !taken.contains(code.as_str());
    if let Some(code) = all.get(repository).filter(free) {
        return code.clone();
    }
    // The same name again and again gets numbers.
    let numbers: Vec<_> = (0..=taken.len()).map(|n| n.to_string()).collect();
    let again = numbers.iter();
    let again = codes(again.map(|n| (Client::Claude, n.as_str(), name(repository))));
    again
        .into_values()
        .find(|code| free(&code))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::missions::bench::git;
    use std::path::PathBuf;

    fn letters(missions: &[Counted]) -> Vec<&str> {
        let code = |m: &Counted| m.code.as_ref().map(|(_, _, code)| code.len());
        assert!(missions.iter().all(|m| code(m) == Some(3)));
        let codes = missions.iter().filter_map(|m| m.code.as_ref());
        codes.map(|(_, _, code)| code.as_str()).collect()
    }

    /// Makes a mission in each of these folders, in this order.
    fn missions(db: &VaporStore, folders: &[&Path]) -> Vec<Counted> {
        for (n, folder) in folders.iter().enumerate() {
            let new = vapor_store::missions::NewMission {
                key: format!("{n}"),
                title: "Docs".into(),
                brief: "Check the examples.".into(),
                folder: folder.to_string_lossy().into_owned(),
                by: vapor_proto::missions::Author::Person,
                auto_stop: None,
            };
            db.create_mission(&new, n as u64).unwrap();
        }
        let mut missions = db.counted_missions(9).unwrap().0;
        keep(db, &mut missions).unwrap();
        missions
    }

    #[test]
    fn a_worktree_has_the_letters_of_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(app.join("docs")).unwrap();
        git(&app, &["init", "-q"]);
        git(&app, &["commit", "-q", "--allow-empty", "-m", "Begin"]);
        git(&app, &["worktree", "add", "-q", "../elsewhere"]);
        // A folder without a repository goes by its own name.
        let notes = dir.path().join("notes");
        std::fs::create_dir(&notes).unwrap();
        // Another repository of the same name.
        let other = dir.path().join("other/app");
        std::fs::create_dir_all(&other).unwrap();
        git(&other, &["init", "-q"]);

        let db = VaporStore::open_in_memory("host").unwrap();
        let elsewhere = dir.path().join("elsewhere");
        let folders = [&app, &elsewhere, &app.join("docs"), &notes, &other];
        let folders = folders.map(PathBuf::as_path);
        let made = missions(&db, &folders);
        let all = letters(&made);
        assert_eq!(all[..4], ["app", "app", "app", "not"]);
        assert_ne!(all[4], "app");

        // The letters stay when the folder is gone.
        let before: Vec<String> = all.iter().map(ToString::to_string).collect();
        drop(dir);
        assert_eq!(letters(&missions(&db, &folders)), before);
    }

    #[test]
    fn letters_that_were_given_never_go_to_another_repository() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let names = [
            "/w/charles",
            "/w/charlie",
            "/w/chase",
            "/w/char",
            "/x/charles",
        ];
        let first = missions(&db, &[Path::new(names[0])]);
        assert_eq!(letters(&first), ["cha"]);
        let all = missions(&db, &names.map(Path::new));
        let all = letters(&all);
        assert_eq!(all[0], "cha");
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), names.len());
    }

    #[test]
    fn a_repository_goes_by_the_name_of_its_folder() {
        for (at, its) in [
            ("/src/app/.git", "app"),
            ("/src/app.git", "app"),
            ("/src/app/.bare", "app"),
            ("/src/app/.git/modules/lib", "lib"),
            ("/src/app/", "app"),
            ("/", "/"),
        ] {
            assert_eq!(name(at), its);
        }
    }
}
