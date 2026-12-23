// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Git for missions. Every worker gets a worktree and a branch of its own, so it never touches
//! the person's files or another worker's.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use vapor_os::command_output::capture;

const QUICK: Duration = Duration::from_secs(20);
/// A big repository takes a while to check out.
const CHECKOUT: Duration = Duration::from_secs(300);
const MOST: usize = 1024 * 1024;

/// The folder that every worktree of a repository shares, such as `/src/app/.git`. It costs a
/// few looks at the disk, so the program may ask at every check.
pub(super) fn repository(folder: &Path) -> Option<PathBuf> {
    let mut found = folder.ancestors().map(|at| at.join(".git"));
    let dot = found.find(|at| at.exists())?;
    if dot.is_dir() {
        return dot.canonicalize().ok();
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let own = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let own = dot.parent()?.join(own);
    let shared = match std::fs::read_to_string(own.join("commondir")) {
        Ok(shared) => own.join(shared.trim()),
        // A submodule has a repository of its own.
        Err(_) => own,
    };
    shared.canonicalize().ok()
}

/// A repository without a commit has nothing that a worktree could start from.
pub(super) fn has_commit(folder: &Path) -> bool {
    quick(folder, &["rev-parse", "-q", "--verify", "HEAD"]).is_ok()
}

/// A worker's own copy of the mission's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Copy {
    /// Where the worker starts. It is as deep in the copy as the mission's folder is in its
    /// repository.
    pub(super) folder: PathBuf,
    pub(super) branch: String,
    /// The commit that the branch started from, in short.
    pub(super) from: String,
}

fn branch(mission: &str, worker: &str) -> String {
    format!("vapor/{mission}/{worker}")
}

/// All worktrees of a mission. The name of each says which repository it belongs to, because
/// some tools take the name of the folder as the name of the project.
fn copies(state: &Path, mission: &str) -> PathBuf {
    all(state).join(mission)
}

fn all(state: &Path) -> PathBuf {
    state.join("worktrees")
}

/// Makes the worktree of a worker, or finds the one it has.
pub(super) fn copy(
    state: &Path,
    folder: &Path,
    mission: &str,
    worker: &str,
) -> Result<Copy, String> {
    let top = PathBuf::from(quick(folder, &["rev-parse", "--show-toplevel"])?);
    let inside = quick(folder, &["rev-parse", "--show-prefix"])?;
    let name = top.file_name().unwrap_or_default().to_string_lossy();
    let short = mission.strip_prefix("m-").unwrap_or(mission);
    let at = copies(state, mission).join(format!("{name}-{short}-{worker}"));
    let branch = branch(mission, worker);
    if !at.join(".git").exists() {
        let parent = at.parent().ok_or("The worktree has no place.")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let place = at.to_string_lossy();
        // A worker that comes back after its worktree went away has a branch already.
        let known = format!("refs/heads/{branch}");
        let add = if quick(folder, &["rev-parse", "-q", "--verify", &known]).is_ok() {
            vec!["worktree", "add", &place, &branch]
        } else {
            vec!["worktree", "add", "-b", &branch, &place, "HEAD"]
        };
        git(folder, &add, CHECKOUT)?;
    }
    Ok(Copy {
        folder: at.join(inside),
        from: quick(folder, &["rev-parse", "--short", "HEAD"])?,
        branch,
    })
}

/// A worktree that is there.
pub(super) struct Kept {
    pub(super) mission: String,
    pub(super) worker: String,
    pub(super) at: PathBuf,
}

pub(super) fn kept(state: &Path) -> Vec<Kept> {
    let inside = |at: &Path| {
        let entries = std::fs::read_dir(at).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect::<Vec<_>>()
    };
    let name = |at: &Path| Some(at.file_name()?.to_str()?.to_owned());
    let missions = inside(&all(state)).into_iter();
    let copies = missions.flat_map(|mission| inside(&mission));
    let kept = copies.filter_map(|at| {
        Some(Kept {
            mission: name(at.parent()?)?,
            worker: name(&at)?.rsplit_once('-')?.1.into(),
            at,
        })
    });
    kept.collect()
}

/// Removes the worktree of a worker that ended, once everything in it is merged. `merged` is
/// the commit of its pull request that was. Git refuses to remove a worktree with changes.
pub(super) fn tidy(folder: &Path, kept: &Kept, merged: Option<&str>) {
    let at = &kept.at;
    let clean = quick(at, &["status", "--porcelain"]).is_ok_and(|text| text.is_empty());
    let head = quick(at, &["rev-parse", "HEAD"]).ok();
    let safe = || (merged.is_some() && head.as_deref() == merged) || nothing_new(at, folder);
    if !clean || !safe() {
        return;
    }
    let remove = ["worktree", "remove", &at.to_string_lossy()];
    if git(folder, &remove, CHECKOUT).is_ok() {
        let branch = branch(&kept.mission, &kept.worker);
        let _ = quick(folder, &["branch", "-D", &branch]);
        // The mission's folder goes with its last worktree.
        let _ = at.parent().map(std::fs::remove_dir);
    }
}

/// Whether merging what a worktree has would change nothing, in the mission's folder or in
/// the branch that the repository's remote names first. A squashed merge counts too.
fn nothing_new(at: &Path, folder: &Path) -> bool {
    let has = quick(folder, &["rev-parse", "HEAD"]);
    let remote = quick(
        at,
        &["rev-parse", "-q", "--verify", "refs/remotes/origin/HEAD"],
    );
    has.into_iter().chain(remote).any(|base| {
        let merged = quick(at, &["merge-tree", "--write-tree", &base, "HEAD"]);
        let before = quick(at, &["rev-parse", &format!("{base}^{{tree}}")]);
        merged.is_ok() && merged == before
    })
}

/// What a manager has to know about the repository. `workers` has the folder of each worker,
/// by its name.
pub(super) fn describe(folder: &Path, workers: &BTreeMap<String, String>) -> String {
    if repository(folder).is_none() {
        return "The folder isn't under git.".into();
    }
    let mut text = String::new();
    let mut show = |title: &str, at: &Path, args: &[&str], most: usize| {
        let said = quick(at, args).unwrap_or_else(|why| format!("(git failed: {why})"));
        let lines: Vec<_> = said.lines().take(most).collect();
        let left = said.lines().count().saturating_sub(most);
        let _ = write!(text, "{title}\n\n{}\n", lines.join("\n"));
        if left > 0 {
            let _ = writeln!(text, "… {left} more lines");
        }
        text.push('\n');
    };
    let log = ["log", "-10", "--date=iso-strict", "--format=%h %ad %an: %s"];
    let status = ["status", "--short", "--branch"];
    show("The mission's folder:", folder, &status, 40);
    show("Its newest commits:", folder, &log, 10);
    show("Worktrees:", folder, &["worktree", "list"], 40);
    let Ok(base) = quick(folder, &["rev-parse", "HEAD"]) else {
        return text;
    };
    let since = format!("{base}..HEAD");
    let changed = format!("{base}...HEAD");
    for (name, place) in workers {
        let place = Path::new(place);
        if place == folder || !place.is_dir() {
            continue;
        }
        show(
            &format!("{name}, what isn't committed:"),
            place,
            &status,
            30,
        );
        let new = ["log", "-20", "--format=%h %s", &since];
        show(&format!("{name}, its new commits:"), place, &new, 20);
        let files = ["diff", "--stat=100", &changed];
        show(
            &format!("{name}, the files they change:"),
            place,
            &files,
            40,
        );
    }
    text
}

fn quick(at: &Path, args: &[&str]) -> Result<String, String> {
    git(at, args, QUICK)
}

fn git(at: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(at).args(args);
    // Looking at a repository must not get in the way of whoever works in it.
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    for own in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        command.env_remove(own);
    }
    let until = Instant::now() + limit;
    let out = capture(&mut command, MOST, || Instant::now() >= until);
    let out = out.map_err(|e| format!("git {}: {e}", args[0]))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim_end().into());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    let why = why.lines().rfind(|line| !line.trim().is_empty());
    Err(format!("git {}: {}", args[0], why.unwrap_or("it failed")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A repository with one commit, and a place for worktrees.
    fn bench() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (app, state) = (root.join("app"), root.join("state"));
        std::fs::create_dir_all(app.join("web")).unwrap();
        run(&app, &["init", "-q", "-b", "main"]);
        std::fs::write(app.join("web/a.txt"), "one\n").unwrap();
        commit(&app, "Start");
        (dir, app, state)
    }

    fn run(at: &Path, args: &[&str]) -> String {
        let own = ["-c", "user.name=T", "-c", "user.email=t@example.com"];
        let args: Vec<_> = own.iter().chain(args).copied().collect();
        quick(at, &args).unwrap()
    }

    fn commit(at: &Path, message: &str) {
        run(at, &["add", "-A"]);
        run(
            at,
            &["-c", "commit.gpgsign=false", "commit", "-qm", message],
        );
    }

    #[test]
    fn a_worker_gets_one_copy_of_its_own() {
        let (_dir, app, state) = bench();
        let web = app.join("web");
        let first = copy(&state, &web, "m-12ab", "w1").unwrap();
        assert!(first.folder.ends_with("m-12ab/app-12ab-w1/web"));
        assert_eq!(first.branch, "vapor/m-12ab/w1");
        assert_eq!(
            run(&first.folder, &["branch", "--show-current"]),
            first.branch
        );
        std::fs::write(first.folder.join("a.txt"), "two\n").unwrap();
        // Asking again changes nothing, and another worker sees none of it.
        assert_eq!(copy(&state, &web, "m-12ab", "w1").unwrap(), first);
        let other = copy(&state, &web, "m-12ab", "w2").unwrap();
        let read = |at: &Path| std::fs::read_to_string(at.join("a.txt")).unwrap();
        assert_eq!(read(&first.folder), "two\n");
        assert_eq!(
            (read(&other.folder), read(&web)),
            ("one\n".into(), "one\n".into())
        );
        // They all belong to the same repository.
        let shared = repository(&web);
        assert!(shared.is_some() && repository(&first.folder) == shared);
        assert_eq!(repository(&state), None);
    }

    #[test]
    fn a_copy_stays_until_its_work_is_merged() {
        let (_dir, app, state) = bench();
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        let tidy = || kept(&state).iter().for_each(|kept| tidy(&app, kept, None));
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        tidy();
        assert!(work.exists(), "it isn't committed");
        commit(&work, "Add b");
        tidy();
        assert!(work.exists(), "it isn't merged");
        // The same change arrives as another commit, as a squashed merge does.
        std::fs::write(app.join("b.txt"), "new\n").unwrap();
        commit(&app, "Add b (#1)");
        tidy();
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
        // A worker that is told more later gets a copy at the same place.
        assert_eq!(copy(&state, &app, "m-1", "w1").unwrap().folder, work);
    }

    #[test]
    fn a_copy_whose_pull_request_merged_goes_too() {
        let (_dir, app, state) = bench();
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        commit(&work, "Add b");
        let merged = run(&work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("c.txt"), "later\n").unwrap();
        commit(&work, "Add c");
        let its = kept(&state).pop().unwrap();
        assert_eq!((its.mission.as_str(), its.worker.as_str()), ("m-1", "w1"));
        tidy(&app, &its, Some(&merged));
        assert!(work.exists(), "a commit came after the merge");
        run(&work, &["reset", "-q", "--hard", &merged]);
        tidy(&app, &its, Some(&merged));
        assert!(!work.exists() && kept(&state).is_empty());
    }

    #[test]
    fn a_manager_reads_what_each_worker_changed() {
        let (_dir, app, state) = bench();
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        commit(&work, "Add b");
        std::fs::write(work.join("c.txt"), "more\n").unwrap();
        let place = |at: &Path| at.to_string_lossy().into_owned();
        let places = [("w1", &work), ("w2", &app)].map(|(name, at)| (name.into(), place(at)));
        let text = describe(&app, &BTreeMap::from(places));
        for words in [
            "## main",
            "Start",
            "w1, its new commits",
            "Add b",
            "b.txt",
            "?? c.txt",
        ] {
            assert!(text.contains(words), "{words:?} is missing in:\n{text}");
        }
        // The random name of the temporary folder is in the text too.
        assert!(!text.contains("w2, "), "{text}");
    }

    #[test]
    fn a_repository_without_a_commit_has_no_copies() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q"]);
        assert!(!has_commit(dir.path()));
        assert!(repository(dir.path()).is_some());
        assert!(describe(Path::new("/"), &BTreeMap::new()).contains("isn't under git"));
    }
}
