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
