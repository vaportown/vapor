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

/// Only a missing entry rules out a repository. A broken link or an unreadable
/// directory must never give a worker permission to use the original folder.
pub(super) fn dot_git(folder: &Path) -> std::io::Result<Option<PathBuf>> {
    for at in folder.canonicalize()?.ancestors() {
        let dot = at.join(".git");
        match dot.symlink_metadata() {
            Ok(_) => return Ok(Some(dot)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// The folder that every worktree of a repository shares, such as `/src/app/.git`. It costs a
/// few looks at the disk, so the program may ask at every check.
pub(super) fn repository(folder: &Path) -> Option<PathBuf> {
    let dot = dot_git(folder).ok()??;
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

/// Whether there is a commit that a worktree can start from. Nothing when Git fails, because
/// then nobody knows. A warning is no failure.
pub(super) fn has_commit(folder: &Path) -> Option<bool> {
    let args = [
        "status",
        "--porcelain=v2",
        "--branch",
        "--no-ahead-behind",
        "--untracked-files=no",
        "--ignore-submodules=all",
    ];
    let status = quick(folder, &args).ok()?;
    let says = |what: &str| status.lines().find_map(|line| line.strip_prefix(what));
    match (says("# branch.oid ")?, says("# branch.head ")?) {
        // Git can't read the branch. It ends well all the same, and warns of nothing.
        ("(initial)", "(unknown)") => None,
        (commit, _) => Some(commit != "(initial)"),
    }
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
        let known = quick(
            folder,
            &["branch", "--list", "--format=%(refname)", &branch],
        )?;
        let add = if known.is_empty() {
            vec!["worktree", "add", "-b", &branch, &place, "HEAD"]
        } else {
            vec!["worktree", "add", &place, &branch]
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
        entries
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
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

/// Only a session without a landing can use a local merge as proof.
pub(super) enum Merge {
    Local,
    GitHub(String),
}

/// A detached checkout or another worker's branch may disappear too.
/// Check real ancestry, ignoring any local replacements of commit objects.
fn merged_locally(folder: &Path, tip: &str) -> bool {
    let Some(reference) = listing(folder, &["symbolic-ref", "HEAD"]) else {
        return false;
    };
    let base = reference.trim_end();
    base.starts_with("refs/heads/")
        && !base.starts_with("refs/heads/vapor/")
        && listing(
            folder,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                tip,
                base,
            ],
        )
        .is_some()
}

/// Identical files on another branch can hide unmerged history.
pub(super) fn tidy(folder: &Path, kept: &Kept, source: &Merge) -> bool {
    let at = &kept.at;
    let Some(place) = at.to_str() else {
        return false;
    };
    let name = format!("refs/heads/{}", branch(&kept.mission, &kept.worker));
    let branch_ref = ["show-ref", "--verify", "--hash", &name];
    let Some(branch_tip) = listing(folder, &branch_ref) else {
        return false;
    };
    let tip = branch_tip.trim_end();
    let matches =
        |dir, args: &[&str], want: &str| listing(dir, args).is_some_and(|s| s.trim_end() == want);
    let on_tip = || {
        matches(at, &["symbolic-ref", "--no-recurse", "HEAD"], &name)
            && matches(at, &["rev-parse", "--verify", "HEAD^{commit}"], tip)
            && match source {
                Merge::Local => merged_locally(folder, tip),
                Merge::GitHub(head) => head == tip,
            }
    };
    // Cleaning caches may take minutes. Check again before removing the worktree.
    if !on_tip()
        || !unlocked(folder, at)
        || !clean(at)
        || !matches(folder, &branch_ref, tip)
        || !on_tip()
        || git(folder, &["worktree", "remove", place], CHECKOUT).is_err()
    {
        return false;
    }
    let _ = quick(folder, &["update-ref", "--no-deref", "-d", &name, tip]);
    // The mission's folder goes with its last worktree.
    let _ = at.parent().map(std::fs::remove_dir);
    true
}

/// A warning can mean Git couldn't read part of the tree.
fn listing(at: &Path, args: &[&str]) -> Option<String> {
    let out = git_output(at, args, QUICK).ok()?;
    if !out.stderr.is_empty() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Git removes ignored files with a worktree, even a worker's only report.
/// Clear just the caches so that keeping a report doesn't keep the build too.
fn clean(at: &Path) -> bool {
    let args = [
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=normal",
        "--ignored=matching",
        "--ignore-submodules=none",
    ];
    let Some(before) = listing(at, &args) else {
        return false;
    };
    let mut caches = Vec::new();
    let mut finder = Vec::new();
    for entry in before.split_terminator('\0') {
        let ignored = entry.strip_prefix("!! ");
        let Some(path) = ignored.or_else(|| entry.strip_prefix("?? ")) else {
            return false;
        };
        let file = Path::new(path);
        let metadata = file.file_name().is_some_and(|name| name == ".DS_Store")
            && at.join(file).symlink_metadata().is_ok_and(|m| m.is_file());
        if ignored.is_some() {
            if metadata || in_cache(at, file) {
                caches.push(path);
            }
        } else if metadata {
            finder.push(path);
        } else {
            return false;
        }
    }
    if caches.is_empty() && finder.is_empty() {
        return before.is_empty();
    }
    // Keep Git's protection for tracked files and nested repositories. Never
    // give clean a pattern or an empty list, which would clean the whole tree.
    for (flags, paths) in [("-qfdX", caches), ("-qf", finder)] {
        for batch in paths.chunks(128) {
            let mut args = vec!["--literal-pathspecs", "clean", flags, "--"];
            args.extend_from_slice(batch);
            if git(at, &args, CHECKOUT).is_err() {
                return false;
            }
        }
    }
    listing(at, &args).is_some_and(|after| after.is_empty())
}

fn unlocked(folder: &Path, at: &Path) -> bool {
    let Ok(place) = at.canonicalize() else {
        return false;
    };
    let args = ["worktree", "list", "--porcelain", "-z"];
    let Some(list) = listing(folder, &args) else {
        return false;
    };
    // The first record is the main checkout.
    list.split("\0\0").skip(1).any(|record| {
        let mut fields = record.split('\0');
        let path = fields.next().and_then(|s| s.strip_prefix("worktree "));
        path.is_some_and(|path| Path::new(path) == place)
            && !fields.any(|field| field.starts_with("locked"))
    })
}

fn in_cache(at: &Path, path: &Path) -> bool {
    path.ancestors().any(|dir| {
        let Some(name) = dir.file_name() else {
            return false;
        };
        let here = at.join(dir);
        here.symlink_metadata().is_ok_and(|m| m.is_dir())
            && (matches!(
                name.to_str(),
                Some(
                    "target"
                        | "node_modules"
                        | ".venv"
                        | "__pycache__"
                        | "dist"
                        | "build"
                        | ".next"
                )
            ) || here
                .join("CACHEDIR.TAG")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file()))
    })
}

/// What a folder holds, for a manager that can't look.
fn holds(folder: &Path) -> String {
    const MOST: usize = 100;
    let Ok(entries) = std::fs::read_dir(folder) else {
        return "Vapor can't look into it.".into();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .map(|at| at.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".git")
        .collect();
    names.sort_unstable();
    match names.len() {
        0 => "It is empty.".into(),
        n if n > MOST => {
            let some = names[..MOST].join(", ");
            format!("It holds {some}, and {} more.", n - MOST)
        }
        _ => format!("It holds {}.", names.join(", ")),
    }
}

/// What a manager has to know about the repository. `workers` has the folder of each worker,
/// by its name.
pub(super) fn describe(folder: &Path, workers: &BTreeMap<String, String>) -> String {
    let holds = holds(folder);
    if matches!(dot_git(folder), Ok(None)) {
        return format!("The folder isn't under git. {holds}");
    }
    let mut text = format!("The mission's folder is under git. {holds}\n\n");
    let mut show = |title: &str, at: &Path, args: &[&str], most: usize| {
        let said = quick(at, args).unwrap_or_else(|why| format!("(git failed: {why})"));
        // One line of a generated file can be longer than everything else together.
        let short = |line: &str| line.chars().take(300).collect::<String>();
        let lines: Vec<_> = said.lines().take(most).map(short).collect();
        let left = said.lines().count().saturating_sub(most);
        let _ = write!(text, "{title}\n\n{}\n", lines.join("\n"));
        if left > 0 {
            let _ = writeln!(text, "… {left} more lines");
        }
        text.push('\n');
    };
    let log = ["log", "-10", "--date=iso-strict", "--format=%h %ad %an: %s"];
    let status = ["status", "--short", "--branch"];
    show("What isn't committed in it:", folder, &status, 40);
    show("Its newest commits:", folder, &log, 10);
    show("Worktrees:", folder, &["worktree", "list"], 40);
    let Ok(base) = quick(folder, &["rev-parse", "HEAD"]) else {
        return text;
    };
    let since = format!("{base}..HEAD");
    let changed = format!("{base}...HEAD");
    let places = workers.iter().map(|(name, place)| (name, Path::new(place)));
    let copies: Vec<_> = places
        .filter(|(_, place)| *place != folder && place.is_dir())
        .collect();
    for (name, place) in &copies {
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
    for (name, place) in copies {
        let diff = ["diff", "--no-ext-diff", "--no-textconv", &changed];
        show(&format!("{name}, the changes:"), place, &diff, 200);
    }
    text
}

fn quick(at: &Path, args: &[&str]) -> Result<String, String> {
    git(at, args, QUICK)
}

fn git(at: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let out = git_output(at, args, limit)?;
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().into())
}

fn git_output(at: &Path, args: &[&str], limit: Duration) -> Result<std::process::Output, String> {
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
        return Ok(out);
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
    fn local_cleanup_requires_the_workers_commit_on_the_mission_branch() {
        let (_dir, app, state) = bench();
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let its = &kept(&state)[0];
        let base = run(&app, &["rev-parse", "HEAD"]);
        std::fs::write(worker.folder.join("report"), "only copy").unwrap();
        commit(&worker.folder, "Write report");
        let tip = run(&worker.folder, &["rev-parse", "HEAD"]);

        // Looking at the worker's commit without merging it doesn't count.
        run(&app, &["checkout", "-q", "--detach", &tip]);
        assert!(!tidy(&app, its, &Merge::Local));
        run(&app, &["checkout", "-q", "-b", "vapor/m-1/w2"]);
        assert!(!tidy(&app, its, &Merge::Local));
        run(&app, &["checkout", "-q", "main"]);
        assert!(!tidy(&app, its, &Merge::Local));
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);

        run(&app, &["merge", "--ff-only", &worker.branch]);
        std::fs::write(app.join("next"), "later").unwrap();
        commit(&app, "Keep working");
        // A watch for a different commit still blocks cleanup.
        assert!(!tidy(&app, its, &Merge::GitHub(base)));
        assert!(worker.folder.exists());
        assert!(tidy(&app, its, &Merge::Local));
        assert!(!worker.folder.exists());
        assert_eq!(run(&app, &["branch", "--list", &worker.branch]), "");
        assert_eq!(run(&app, &["rev-parse", "vapor/m-1/w2"]), tip);
        assert_eq!(
            std::fs::read_to_string(app.join("report")).unwrap(),
            "only copy"
        );
    }

    #[test]
    fn a_copy_stays_until_its_work_is_merged() {
        let (_dir, app, state) = bench();
        std::fs::write(app.join(".gitignore"), "target/\n").unwrap();
        commit(&app, "Ignore the cache");
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        let its = &kept(&state)[0];
        let base = run(&app, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        assert!(!tidy(&app, its, &Merge::GitHub(base)));
        assert!(work.exists(), "it isn't committed");
        commit(&work, "Add b");
        let tip = run(&work, &["rev-parse", "HEAD"]);
        // A different commit with identical files proves nothing about this branch.
        std::fs::write(app.join("b.txt"), "new\n").unwrap();
        commit(&app, "Add b (#1)");
        let other = run(&app, &["rev-parse", "HEAD"]);
        assert_ne!(tip, other);
        std::fs::create_dir(work.join("target")).unwrap();
        std::fs::write(work.join("target/CACHEDIR.TAG"), "").unwrap();
        run(&app, &["update-ref", "refs/remotes/origin/HEAD", &other]);
        for source in [Merge::Local, Merge::GitHub(other)] {
            assert!(!tidy(&app, its, &source));
            assert!(work.join("target/CACHEDIR.TAG").exists());
            assert_eq!(run(&app, &["rev-parse", "vapor/m-1/w1"]), tip);
        }
        std::fs::remove_file(work.join("target/CACHEDIR.TAG")).unwrap();
        assert!(tidy(&app, its, &Merge::GitHub(tip)));
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
        // A worker that is told more later gets a copy at the same place.
        assert_eq!(copy(&state, &app, "m-1", "w1").unwrap().folder, work);
    }

    #[test]
    fn a_detached_checkout_cannot_erase_the_workers_commits() {
        let (_dir, app, state) = bench();
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let work = &worker.folder;
        let base = run(work, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("report"), "only copy").unwrap();
        commit(work, "Write report");
        let tip = run(work, &["rev-parse", "HEAD"]);
        run(work, &["checkout", "-q", "--detach", &base]);

        tidy(&app, &kept(&state)[0], &Merge::GitHub(base));
        assert!(work.exists());
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);

        // Even a merged tip doesn't authorize removing somebody else's checkout.
        run(work, &["checkout", "-q", "-b", "other", &tip]);
        tidy(&app, &kept(&state)[0], &Merge::GitHub(tip.clone()));
        assert!(work.exists());
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);
    }

    #[test]
    fn an_ignored_report_keeps_the_copy_but_build_caches_can_go() {
        let (_dir, app, state) = bench();
        let caches = [
            "target",
            "node_modules",
            ".venv",
            "__pycache__",
            "dist",
            "build",
            ".next",
            "scratch",
        ];
        std::fs::write(
            app.join(".gitignore"),
            format!("reports/\n{}", caches.join("\n")),
        )
        .unwrap();
        commit(&app, "Ignore reports and caches");
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let work = &worker.folder;
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        for name in caches {
            let cache = work.join("web").join(name);
            std::fs::create_dir(&cache).unwrap();
            std::fs::write(cache.join("output"), "generated").unwrap();
        }
        std::fs::write(work.join("web/scratch/CACHEDIR.TAG"), "").unwrap();
        let reports = work.join("reports");
        std::fs::create_dir(&reports).unwrap();
        let report = reports.join("result");
        std::fs::write(&report, "only copy").unwrap();
        run(&app, &["worktree", "lock", work.to_str().unwrap()]);
        tidy(&app, its, &merged);
        assert!(work.join("web/target/output").exists());
        run(&app, &["worktree", "unlock", work.to_str().unwrap()]);
        tidy(&app, its, &merged);
        assert_eq!(std::fs::read_to_string(&report).unwrap(), "only copy");
        for name in caches {
            assert!(!work.join("web").join(name).exists(), "{name} was kept");
        }
        assert_eq!(
            run(&app, &["rev-parse", &worker.branch]),
            run(&app, &["rev-parse", "HEAD"])
        );

        // A file with the name of a build directory is still a file.
        let file = work.join("target");
        std::fs::rename(&report, &file).unwrap();
        std::fs::remove_dir(reports).unwrap();
        tidy(&app, its, &merged);
        assert!(file.exists());
        std::fs::remove_file(file).unwrap();
        run(&app, &["worktree", "lock", work.to_str().unwrap()]);
        tidy(&app, its, &merged);
        assert!(work.exists());
        assert!(quick(&app, &["rev-parse", "--verify", &worker.branch]).is_ok());
        run(&app, &["worktree", "unlock", work.to_str().unwrap()]);
        tidy(&app, its, &merged);
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
    }

    #[test]
    fn finder_metadata_alone_does_not_keep_a_worktree() {
        let (_dir, app, state) = bench();
        std::fs::write(app.join(".gitignore"), "/.DS_Store\n").unwrap();
        commit(&app, "Ignore Finder metadata at the root");
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let work = &worker.folder;
        for path in [".DS_Store", "web/.DS_Store"] {
            std::fs::write(work.join(path), "metadata").unwrap();
        }
        let draft = work.join("web/draft");
        std::fs::write(&draft, "only copy").unwrap();
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        tidy(&app, its, &merged);
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "only copy");
        std::fs::remove_file(draft).unwrap();
        tidy(&app, its, &merged);
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
    }

    #[test]
    fn cache_cleanup_preserves_tracked_files_and_treats_names_literally() {
        let (_dir, app, state) = bench();
        std::fs::create_dir(app.join("dist")).unwrap();
        std::fs::write(app.join("dist/source"), "tracked").unwrap();
        run(&app, &["add", "-f", "dist/source"]);
        std::fs::write(app.join(".gitignore"), "dist/*.js\nscratch*/\n").unwrap();
        commit(&app, "Keep the source beside its output");
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        std::fs::write(work.join("dist/output.js"), "generated").unwrap();
        std::fs::create_dir(work.join("scratch[1]")).unwrap();
        std::fs::write(work.join("scratch[1]/CACHEDIR.TAG"), "").unwrap();
        std::fs::create_dir(work.join("scratch1")).unwrap();
        std::fs::write(work.join("scratch1/report"), "only copy").unwrap();
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        tidy(&app, its, &merged);
        assert_eq!(
            std::fs::read_to_string(work.join("scratch1/report")).unwrap(),
            "only copy"
        );
        assert_eq!(
            std::fs::read_to_string(work.join("dist/source")).unwrap(),
            "tracked"
        );
        assert!(!work.join("dist/output.js").exists());
        assert!(!work.join("scratch[1]").exists());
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
        tidy(&app, &its, &Merge::GitHub(merged.clone()));
        assert!(work.exists(), "a commit came after the merge");
        run(&work, &["reset", "-q", "--hard", &merged]);
        tidy(&app, &its, &Merge::GitHub(merged));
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
            // Not every client can open a file, so the text has what matters.
            "It holds web.",
            "+new",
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
        assert_eq!(has_commit(dir.path()), Some(false));
        assert!(repository(dir.path()).is_some());
        assert!(describe(Path::new("/"), &BTreeMap::new()).contains("isn't under git"));
    }

    #[test]
    fn a_failing_git_is_neither_a_folder_without_git_nor_one_without_a_commit() {
        let (_dir, app, _state) = bench();
        // Git warns of this with every command.
        run(&app, &["config", "core.fsync", "nonsense"]);
        assert_eq!(has_commit(&app), Some(true));
        std::fs::write(app.join(".git/refs/heads/main"), "nonsense").unwrap();
        assert_eq!(has_commit(&app), None);
        std::fs::remove_file(app.join(".git/HEAD")).unwrap();
        assert_eq!(has_commit(&app), None);
        let text = describe(&app, &BTreeMap::new());
        assert!(text.contains("git failed: git status: fatal: "), "{text}");
    }
}
