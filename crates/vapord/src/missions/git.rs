// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Git for missions. Every worker gets a worktree and a branch of its own, so it never touches
//! the person's files or another worker's.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use vapor_core::secrets::redact_secrets;
use vapor_os::command_output::capture;

const QUICK: Duration = Duration::from_secs(20);
/// A big repository takes a while to check out.
const CHECKOUT: Duration = Duration::from_secs(300);
const MOST: usize = 1024 * 1024;

pub(crate) use vapor_os::paths::{dot_git, repository};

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
pub(super) fn copy_with_check(
    state: &Path,
    folder: &Path,
    mission: &str,
    worker: &str,
    check: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<Copy, String> {
    let top = PathBuf::from(quick(folder, &["rev-parse", "--show-toplevel"])?);
    let inside = quick(folder, &["rev-parse", "--show-prefix"])?;
    let name = top.file_name().unwrap_or_default().to_string_lossy();
    let short = mission.strip_prefix("m-").unwrap_or(mission);
    let at = copies(state, mission).join(format!("{name}-{short}-{worker}"));
    let branch = branch(mission, worker);
    let new = !at.join(".git").exists();
    if new {
        let parent = at.parent().ok_or("The worktree has no place.")?;
        let place = at.to_string_lossy();
        // A worker that comes back after its worktree went away has a branch already.
        let known = quick(
            folder,
            &["branch", "--list", "--format=%(refname)", &branch],
        )?;
        let start = if known.is_empty() { "HEAD" } else { &known };
        let commit = quick(folder, &["rev-parse", "--verify", start])?;
        check(&at, &commit)?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let add = if known.is_empty() {
            vec!["worktree", "add", "-b", &branch, &place, &commit]
        } else {
            if quick(folder, &["rev-parse", "--verify", start])? != commit {
                return Err("The worker branch changed. Vapor will retry the checkout.".into());
            }
            vec!["worktree", "add", &place, &branch]
        };
        git(folder, &add, CHECKOUT)?;
    }
    Ok(Copy {
        folder: at.join(inside),
        from: quick(
            if new { &at } else { folder },
            &["rev-parse", "--short", "HEAD"],
        )?,
        branch,
    })
}

/// Count the whole tree even if the mission starts in a subdirectory. Git
/// reports a dash for a submodule. The checkout doesn't populate submodules.
/// A sparse checkout counts in full too. Git before 2.36 writes every file to
/// the new worktree. A later one writes only the selected files, so the sum is
/// the most that the checkout can need.
pub(super) fn checkout_bytes(folder: &Path, commit: &str) -> Option<u64> {
    tree_bytes(commit, |args, limit| git(folder, args, limit))
}

/// Give the listing as long as the checkout. An older Git fetches each file
/// that a partial clone lacks to measure it, one after the other.
fn tree_bytes(
    commit: &str,
    git: impl Fn(&[&str], Duration) -> Result<String, String>,
) -> Option<u64> {
    let list = |how| git(&["ls-tree", "-r", "--full-tree", how, commit], CHECKOUT).ok();
    // Git before 2.36 has no `--format`, and a file that a partial clone hasn't
    // fetched ends it. The long listing marks that file as BAD and goes on.
    let sizes = list("--format=%(objectsize)").or_else(|| list("--long"))?;
    sum_sizes(&sizes)
}

/// Each line is a size. In a long listing, the size comes last before the tab
/// and the path. The reserve has to cover a file that Git hasn't fetched.
fn sum_sizes(sizes: &str) -> Option<u64> {
    sizes
        .lines()
        .filter_map(|line| line.split('\t').next()?.rsplit(' ').next())
        .filter(|size| !matches!(*size, "-" | "BAD"))
        .try_fold(0u64, |sum, size| sum.checked_add(size.parse::<u64>().ok()?))
}

/// A worktree that is there.
pub(crate) struct Kept {
    pub(crate) mission: String,
    pub(crate) worker: String,
    pub(crate) at: PathBuf,
}

pub(crate) fn kept(state: &Path) -> Vec<Kept> {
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

#[derive(Debug)]
pub(super) enum Keep {
    Unverified,
    Ignored(String),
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
pub(super) fn tidy_if_idle(
    folder: &Path,
    kept: &Kept,
    source: &Merge,
    idle: impl Fn() -> bool,
) -> Result<(), Keep> {
    let at = &kept.at;
    let place = at.to_str().ok_or(Keep::Unverified)?;
    let name = format!("refs/heads/{}", branch(&kept.mission, &kept.worker));
    let branch_ref = ["show-ref", "--verify", "--hash", &name];
    let branch_tip = listing(folder, &branch_ref).ok_or(Keep::Unverified)?;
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
    if !on_tip() || !unlocked(folder, at) || !idle() {
        return Err(Keep::Unverified);
    }
    clean(at)?;
    // Cleaning caches may take minutes. Check again before removing the worktree.
    if !matches(folder, &branch_ref, tip) || !on_tip() {
        return Err(Keep::Unverified);
    }
    let after = listing(at, STATUS).ok_or(Keep::Unverified)?;
    if !after.is_empty() || !idle() {
        return Err(Keep::Unverified);
    }
    git(folder, &["worktree", "remove", place], CHECKOUT).map_err(|_| Keep::Unverified)?;
    let _ = quick(folder, &["update-ref", "--no-deref", "-d", &name, tip]);
    // The mission's folder goes with its last worktree.
    let _ = at.parent().map(std::fs::remove_dir);
    Ok(())
}

/// A warning can mean Git couldn't read part of the tree.
fn listing(at: &Path, args: &[&str]) -> Option<String> {
    let out = git_output(at, args, QUICK).ok()?;
    if !out.stderr.is_empty() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

const STATUS: &[&str] = &[
    "status",
    "--porcelain",
    "-z",
    "--no-renames",
    "--untracked-files=normal",
    "--ignored=matching",
    "--ignore-submodules=none",
];

/// Git removes ignored files with a worktree, even a worker's only report.
/// Clear just the caches so that keeping a report doesn't keep the build too.
fn clean(at: &Path) -> Result<(), Keep> {
    let before = listing(at, STATUS).ok_or(Keep::Unverified)?;
    let mut caches = Vec::new();
    let mut finder = Vec::new();
    let mut ignored = None;
    let mut dirty = false;
    for entry in before.split_terminator('\0') {
        if let Some(path) = entry.strip_prefix("!! ") {
            if in_cache(at, Path::new(path)) {
                caches.push(path);
            } else if ignored.is_none() {
                ignored = Some(path);
            }
        } else if let Some(path) = entry.strip_prefix("?? ")
            && Path::new(path)
                .file_name()
                .is_some_and(|name| name == ".DS_Store")
            && at.join(path).symlink_metadata().is_ok_and(|m| m.is_file())
        {
            finder.push(path);
        } else {
            // Leave a dirty tree alone, but still look for ignored work to report.
            dirty = true;
        }
    }
    let reason = || match ignored {
        Some(path) => Keep::Ignored(path.to_owned()),
        None => Keep::Unverified,
    };
    if dirty {
        return Err(reason());
    }
    // Keep Git's protection for tracked files and nested repositories. Never
    // give clean a pattern or an empty list, which would clean the whole tree.
    for (flags, paths) in [("-qfdX", caches), ("-qf", finder)] {
        for batch in paths.chunks(128) {
            let mut args = vec!["--literal-pathspecs", "clean", flags, "--"];
            args.extend_from_slice(batch);
            git(at, &args, CHECKOUT).map_err(|_| reason())?;
        }
    }
    if ignored.is_some() {
        return Err(reason());
    }
    Ok(())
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

pub(crate) fn in_cache(at: &Path, path: &Path) -> bool {
    // A test run can put reports and project copies next to caches. Leave
    // this tree out of Git cleanup, even if the runner tags the whole tree.
    if path
        .iter()
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(".test"))
    {
        return false;
    }
    path.ancestors().any(|dir| {
        let Some(name) = dir.file_name() else {
            return false;
        };
        let here = at.join(dir);
        if !here.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return false;
        }
        let regular = |name| {
            here.join(name)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        };
        if name == "node_modules"
            || name == "__pycache__"
            || (name == ".venv" && regular("pyvenv.cfg"))
        {
            return true;
        }
        // Cargo marks its target directory this way. A name alone, or a
        // link to another directory's tag, doesn't identify a cache.
        const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
        let mut header = [0; SIGNATURE.len()];
        regular("CACHEDIR.TAG")
            && std::fs::File::open(here.join("CACHEDIR.TAG"))
                .and_then(|mut file| file.read_exact(&mut header))
                .is_ok()
            && header.as_slice() == SIGNATURE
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

/// A worker can outlive a change of mission folder. Its copy must still
/// name the same directory in the same repository before a manager reads it.
pub(super) fn can_read(folder: &Path, place: &Path) -> bool {
    fn location(at: &Path) -> Option<(PathBuf, PathBuf)> {
        let at = at.canonicalize().ok()?;
        let dot = dot_git(&at).ok()??;
        let inside = at.strip_prefix(dot.parent()?).ok()?;
        Some((repository(&at)?, inside.to_owned()))
    }
    location(folder).is_some_and(|ours| location(place) == Some(ours))
}

/// What a manager has to know about the repository, without passwords. `workers` has the folder
/// of each worker, by its name.
pub(super) fn describe(folder: &Path, workers: &BTreeMap<String, String>) -> String {
    let holds = holds(folder);
    if matches!(dot_git(folder), Ok(None)) {
        return format!("The folder isn't under git. {holds}");
    }
    let mut text = format!("The mission's folder is under git. {holds}\n\n");
    let mut show = |title: &str, at: &Path, args: &[&str], most: usize| {
        let said = quick(at, args).unwrap_or_else(|why| format!("(git failed: {why})"));
        let said = redact_secrets(&said);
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
    let log = [
        "log",
        "-10",
        "--date=iso-strict",
        "--format=%h %ad %an: %s",
        "--",
        ".",
    ];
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
        .map(|(name, place)| (name, place, can_read(folder, place)))
        .collect();
    for (name, place, readable) in &copies {
        show(
            &format!("{name}, what isn't committed:"),
            place,
            &status,
            30,
        );
        if *readable {
            let new = ["log", "-20", "--format=%h %s", &since, "--", "."];
            show(&format!("{name}, its new commits:"), place, &new, 20);
        }
        // Report names and counts across the repository, even when the
        // person's Git settings would hide changes in sibling folders.
        let files = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--numstat",
            &changed,
        ];
        show(
            &format!("{name}, lines added, lines removed, and file:"),
            place,
            &files,
            40,
        );
    }
    for (name, place, readable) in copies {
        if !readable {
            continue;
        }
        // Limit the patch at the source. A rename across the boundary
        // must not bring the old file's contents into the patch.
        let diff = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &changed,
            "--",
            ".",
        ];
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
    // Keep the deadline and reject a partial result, while allowing trees with
    // about a million files. A long listing takes over 100 bytes for each.
    let budget = if args.first() == Some(&"ls-tree") {
        command.env("GIT_NO_LAZY_FETCH", "1");
        128 * MOST
    } else {
        MOST
    };
    command.env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    for own in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        command.env_remove(own);
    }
    let until = Instant::now() + limit;
    let out = capture(&mut command, budget, || Instant::now() >= until);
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
    use crate::missions::bench::git as run;

    const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# Cache directory\n";

    /// A repository with one commit, and a place for worktrees.
    fn bench() -> (tempfile::TempDir, PathBuf, PathBuf) {
        bench_ignoring("")
    }

    fn bench_ignoring(patterns: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (app, state) = (root.join("app"), root.join("state"));
        std::fs::create_dir_all(app.join("web")).unwrap();
        run(&app, &["init", "-q", "--template=", "-b", "main"]);
        std::fs::write(app.join("web/a.txt"), "one\n").unwrap();
        if !patterns.is_empty() {
            std::fs::write(app.join(".gitignore"), patterns).unwrap();
        }
        commit(&app, "Start");
        (dir, app, state)
    }

    fn commit(at: &Path, message: &str) {
        run(at, &["add", "-A"]);
        run(at, &["commit", "-qm", message]);
    }

    fn copy(state: &Path, folder: &Path, mission: &str, worker: &str) -> Result<Copy, String> {
        copy_with_check(state, folder, mission, worker, |_, _| Ok(()))
    }

    fn tidy(folder: &Path, kept: &Kept, source: &Merge) -> Result<(), Keep> {
        tidy_if_idle(folder, kept, source, || true)
    }

    // [shepherd.disk]
    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn low_space_waits_before_making_a_branch_or_directory() {
        let (_dir, app, state) = bench();
        let start = |allow| {
            copy_with_check(&state, &app, "m-1", "w1", |destination, _| {
                assert!(destination.starts_with(state.join("worktrees")));
                allow
            })
        };
        let short = || Err("short of space".to_owned());
        assert_eq!(start(short()), Err("short of space".to_owned()));
        assert!(!state.join("worktrees").exists());
        assert!(run(&app, &["branch", "--list", "vapor/m-1/w1"]).is_empty());
        let started = start(Ok(())).unwrap();
        assert_eq!(start(short()).unwrap(), started);
    }

    // [shepherd.disk]
    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn measure_the_checked_out_commit_including_sibling_folders() {
        let (_dir, app, state) = bench();
        std::fs::write(app.join("asset"), [0; 1024]).unwrap();
        commit(&app, "Add an asset");
        let web = app.join("web");
        let check = |_: &Path, commit: &str| {
            assert_eq!(checkout_bytes(&web, commit), Some(1028));
            Ok(())
        };
        let first = copy_with_check(&state, &web, "m-1", "w1", check).unwrap();
        run(
            &app,
            &[
                "worktree",
                "remove",
                first.folder.parent().unwrap().to_str().unwrap(),
            ],
        );
        std::fs::remove_file(app.join("asset")).unwrap();
        commit(&app, "Drop asset from main");
        let again = copy_with_check(&state, &web, "m-1", "w1", check).unwrap();
        assert_eq!(first.from, again.from);
    }

    // [shepherd.disk]
    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn a_partial_clone_counts_the_files_it_has() {
        let (dir, app, _) = bench();
        std::fs::write(app.join("asset"), [0; 1024]).unwrap();
        commit(&app, "Add an asset");
        run(&app, &["config", "uploadpack.allowFilter", "true"]);
        let from = format!("file://{}", app.display());
        let filter = ["--filter=blob:none", "--sparse"];
        run(
            dir.path(),
            &["clone", "-q", filter[0], filter[1], &from, "part"],
        );
        // The sparse checkout leaves out `web/a.txt`, so Git hasn't fetched it.
        // An older Git fetches the file to measure it.
        let bytes = checkout_bytes(&dir.path().join("part"), "HEAD");
        assert!(matches!(bytes, Some(1024 | 1028)), "{bytes:?}");
    }

    // [shepherd.disk] The listing gets the time that the checkout gets.
    #[test]
    fn a_listing_can_take_as_long_as_the_checkout() {
        let blob = "100644 blob 5626abf0f72e58d7a153368ba57db4c673c0e171";
        let long = format!("{blob}    1024\tasset\n{blob}       4\tweb/a.txt");
        for (short, needs) in [(true, 30), (false, 30), (true, 299), (false, 299)] {
            let git = |args: &[&str], limit: Duration| match args {
                _ if limit < Duration::from_secs(needs) => Err("git ls-tree: timed out".into()),
                [.., "--format=%(objectsize)", "HEAD"] if short => Ok("1024\n4".to_owned()),
                [.., "--long", "HEAD"] if !short => Ok(long.clone()),
                _ => Err("git ls-tree: usage".into()),
            };
            assert_eq!(tree_bytes("HEAD", git), Some(1028), "{short} {needs}");
        }
    }

    #[test]
    fn a_long_listing_has_the_same_sizes() {
        let blob = "100644 blob 5626abf0f72e58d7a153368ba57db4c673c0e171";
        let commit = "160000 commit 5626abf0f72e58d7a153368ba57db4c673c0e171";
        let long = format!(
            "{blob}    1024\tweb/7 8\n{commit}       -\tsub\n{blob}     BAD\tdocs/9\n{blob} 12345678\t\"odd\\tna\\nme 5\""
        );
        assert_eq!(sum_sizes(&long), Some(1024 + 12_345_678));
        assert_eq!(sum_sizes(&format!("{blob}    ?\t1")), None);
    }

    #[test]
    fn malformed_or_overflowing_sizes_are_unknown() {
        assert_eq!(sum_sizes("0\n-\n4\n"), Some(4));
        assert_eq!(sum_sizes("127\n?"), None);
        assert_eq!(sum_sizes("18446744073709551615\n1"), None);
    }

    proptest::proptest! {
        #[test]
        fn every_file_contributes_once(sizes in proptest::collection::vec(proptest::option::of(proptest::prelude::any::<u64>()), 0..64)) {
            let text = sizes.iter().map(|v| v.map_or_else(|| "-".into(), |v| v.to_string())).collect::<Vec<_>>().join("\n");
            let total: u128 = sizes.into_iter().flatten().map(u128::from).sum();
            proptest::prop_assert_eq!(sum_sizes(&text), u64::try_from(total).ok());
        }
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
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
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
        tidy(&app, its, &Merge::Local).unwrap_err();
        run(&app, &["checkout", "-q", "-b", "vapor/m-1/w2"]);
        tidy(&app, its, &Merge::Local).unwrap_err();
        run(&app, &["checkout", "-q", "main"]);
        tidy(&app, its, &Merge::Local).unwrap_err();
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);

        run(&app, &["merge", "--ff-only", &worker.branch]);
        std::fs::write(app.join("next"), "later").unwrap();
        commit(&app, "Keep working");
        // A watch for a different commit still blocks cleanup.
        tidy(&app, its, &Merge::GitHub(base)).unwrap_err();
        // Another session enters after the cache check.
        let idle = std::cell::Cell::new(true);
        tidy_if_idle(&app, its, &Merge::Local, || idle.replace(false)).unwrap_err();
        assert!(!idle.get());
        assert!(worker.folder.exists());
        tidy(&app, its, &Merge::Local).unwrap();
        assert!(!worker.folder.exists());
        assert_eq!(run(&app, &["branch", "--list", &worker.branch]), "");
        assert_eq!(run(&app, &["rev-parse", "vapor/m-1/w2"]), tip);
        assert_eq!(
            std::fs::read_to_string(app.join("report")).unwrap(),
            "only copy"
        );
    }

    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn a_copy_stays_until_its_work_is_merged() {
        let (_dir, app, state) = bench_ignoring("target/\n");
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        let its = &kept(&state)[0];
        let base = run(&app, &["rev-parse", "HEAD"]);
        std::fs::write(work.join("b.txt"), "new\n").unwrap();
        tidy(&app, its, &Merge::GitHub(base)).unwrap_err();
        assert!(work.exists(), "it isn't committed");
        commit(&work, "Add b");
        let tip = run(&work, &["rev-parse", "HEAD"]);
        // A different commit with identical files proves nothing about this branch.
        std::fs::write(app.join("b.txt"), "new\n").unwrap();
        commit(&app, "Add b (#1)");
        let other = run(&app, &["rev-parse", "HEAD"]);
        assert_ne!(tip, other);
        std::fs::create_dir(work.join("target")).unwrap();
        std::fs::write(work.join("target/CACHEDIR.TAG"), TAG).unwrap();
        run(&app, &["update-ref", "refs/remotes/origin/HEAD", &other]);
        for source in [Merge::Local, Merge::GitHub(other)] {
            tidy(&app, its, &source).unwrap_err();
            assert!(work.join("target/CACHEDIR.TAG").exists());
            assert_eq!(run(&app, &["rev-parse", "vapor/m-1/w1"]), tip);
        }
        tidy(&app, its, &Merge::GitHub(tip)).unwrap();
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

        tidy(&app, &kept(&state)[0], &Merge::GitHub(base)).unwrap_err();
        assert!(work.exists());
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);

        // Even a merged tip doesn't authorize removing somebody else's checkout.
        run(work, &["checkout", "-q", "-b", "other", &tip]);
        tidy(&app, &kept(&state)[0], &Merge::GitHub(tip.clone())).unwrap_err();
        assert!(work.exists());
        assert_eq!(run(&app, &["rev-parse", &worker.branch]), tip);
    }

    // [shepherd.disk]
    #[test]
    fn a_tag_on_test_output_does_not_make_reports_or_nested_projects_disposable() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let output = root.join(".test");
        std::fs::create_dir_all(output.join("copies/node_modules")).unwrap();
        std::fs::create_dir(output.join("cache")).unwrap();
        std::fs::write(output.join("cache/CACHEDIR.TAG"), TAG).unwrap();
        std::fs::write(output.join("CACHEDIR.TAG"), TAG).unwrap();
        for path in [
            ".test/",
            ".test/cache/",
            ".test/results.json",
            ".test/copies/node_modules/",
        ] {
            assert!(!in_cache(root, Path::new(path)), "{path}");
        }
    }

    #[test]
    fn ignored_output_folders_keep_their_reports_without_a_cache_marker() {
        let folders = [
            "build", "dist", "out", ".next", "target", ".venv", "scratch",
        ];
        let (_dir, app, state) = bench_ignoring(&folders.join("\n"));
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        for name in folders {
            let dir = work.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("results.pdf"), "only copy").unwrap();
        }
        std::fs::write(work.join("scratch/CACHEDIR.TAG"), "not a cache").unwrap();
        #[cfg(unix)]
        {
            std::fs::write(state.join("tag"), TAG).unwrap();
            std::os::unix::fs::symlink(state.join("tag"), work.join("build/CACHEDIR.TAG")).unwrap();
            std::os::unix::fs::symlink(state.join("tag"), work.join(".venv/pyvenv.cfg")).unwrap();
        }
        let its = &kept(&state)[0];
        tidy(&app, its, &Merge::Local).unwrap_err();
        for name in folders {
            let report = work.join(name).join("results.pdf");
            assert_eq!(
                std::fs::read_to_string(report).unwrap(),
                "only copy",
                "{name}"
            );
        }
    }

    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn an_ignored_report_keeps_the_copy_but_build_caches_can_go() {
        let caches = ["target", "node_modules", ".venv", "__pycache__", "scratch"];
        let (_dir, app, state) = bench_ignoring(&format!("reports/\n{}", caches.join("\n")));
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let work = &worker.folder;
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        for name in caches {
            let cache = work.join("web").join(name);
            std::fs::create_dir(&cache).unwrap();
            std::fs::write(cache.join("output"), "generated").unwrap();
        }
        std::fs::write(work.join("web/target/CACHEDIR.TAG"), TAG).unwrap();
        std::fs::write(work.join("web/scratch/CACHEDIR.TAG"), TAG).unwrap();
        std::fs::write(work.join("web/.venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let reports = work.join("reports");
        std::fs::create_dir(&reports).unwrap();
        let report = reports.join("result");
        std::fs::write(&report, "only copy").unwrap();
        run(&app, &["worktree", "lock", work.to_str().unwrap()]);
        tidy(&app, its, &merged).unwrap_err();
        assert!(work.join("web/target/output").exists());
        run(&app, &["worktree", "unlock", work.to_str().unwrap()]);
        tidy(&app, its, &merged).unwrap_err();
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
        tidy(&app, its, &merged).unwrap_err();
        assert!(file.exists());
        std::fs::remove_file(file).unwrap();
        run(&app, &["worktree", "lock", work.to_str().unwrap()]);
        tidy(&app, its, &merged).unwrap_err();
        assert!(work.exists());
        assert!(quick(&app, &["rev-parse", "--verify", &worker.branch]).is_ok());
        run(&app, &["worktree", "unlock", work.to_str().unwrap()]);
        tidy(&app, its, &merged).unwrap();
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
    }

    #[test]
    fn only_untracked_finder_metadata_can_go_without_a_cache_marker() {
        let (_dir, app, state) = bench_ignoring("/.DS_Store\n!web/.DS_Store\n");
        let worker = copy(&state, &app, "m-1", "w1").unwrap();
        let work = &worker.folder;
        for path in [".DS_Store", "web/.DS_Store"] {
            std::fs::write(work.join(path), "metadata").unwrap();
        }
        let draft = work.join("web/draft");
        std::fs::write(&draft, "only copy").unwrap();
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        assert!(
            matches!(tidy(&app, its, &merged), Err(Keep::Ignored(path)) if path == ".DS_Store")
        );
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "only copy");
        std::fs::remove_file(draft).unwrap();
        tidy(&app, its, &merged).unwrap_err();
        assert!(work.join(".DS_Store").exists());
        assert!(!work.join("web/.DS_Store").exists());
        std::fs::remove_file(work.join(".DS_Store")).unwrap();
        tidy(&app, its, &merged).unwrap();
        assert!(!work.exists());
        assert_eq!(run(&app, &["branch", "--list", "vapor/*"]), "");
    }

    #[test]
    fn cache_cleanup_preserves_tracked_files_and_treats_names_literally() {
        let (_dir, app, state) = bench();
        std::fs::create_dir(app.join("dist")).unwrap();
        std::fs::write(app.join("dist/source"), "tracked").unwrap();
        std::fs::write(app.join("dist/CACHEDIR.TAG"), TAG).unwrap();
        run(&app, &["add", "-f", "dist/source", "dist/CACHEDIR.TAG"]);
        std::fs::write(app.join(".gitignore"), "dist/*.js\nscratch*/\n").unwrap();
        commit(&app, "Keep the source beside its output");
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        std::fs::write(work.join("dist/output.js"), "generated").unwrap();
        std::fs::create_dir(work.join("scratch[1]")).unwrap();
        std::fs::write(work.join("scratch[1]/CACHEDIR.TAG"), TAG).unwrap();
        std::fs::create_dir(work.join("scratch1")).unwrap();
        std::fs::write(work.join("scratch1/report"), "only copy").unwrap();
        let its = &kept(&state)[0];
        let merged = Merge::GitHub(run(&app, &["rev-parse", "HEAD"]));
        tidy(&app, its, &merged).unwrap_err();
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
        tidy(&app, &its, &Merge::GitHub(merged.clone())).unwrap_err();
        assert!(work.exists(), "a commit came after the merge");
        run(&work, &["reset", "-q", "--hard", &merged]);
        tidy(&app, &its, &Merge::GitHub(merged)).unwrap();
        assert!(!work.exists() && kept(&state).is_empty());
    }

    #[test]
    fn a_manager_reads_what_each_worker_changed() {
        let (_dir, app, state) = bench();
        let work = copy(&state, &app, "m-1", "w1").unwrap().folder;
        // A line ends after 300 characters, and the filter wouldn't know half of this key.
        let key = "Kf8sQz2LmX9vTb4R";
        let long = format!("{} {key}", "x".repeat(290));
        let new = format!("new\nDB_PASSWORD=hunter2\n{long}\n");
        std::fs::write(work.join("b.txt"), new).unwrap();
        commit(&work, "Add b with TOKEN=hunter2");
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
            "+DB_PASSWORD=[redacted]",
        ] {
            assert!(text.contains(words), "{words:?} is missing in:\n{text}");
        }
        assert!(
            !text.contains("hunter2") && !text.contains(&key[..6]),
            "{text}"
        );
        // The random name of the temporary folder is in the text too.
        assert!(!text.contains("w2, "), "{text}");
    }

    // [missions.reads-only]
    #[test]
    #[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
    fn a_manager_gets_only_names_and_counts_outside_its_folder() {
        let (_dir, app, state) = bench();
        let web = app.join("web");
        std::fs::create_dir(app.join("private")).unwrap();
        std::fs::write(app.join("private/list"), "old sibling line\n").unwrap();
        let page = "A page that can now be published.\n".repeat(4);
        std::fs::write(
            app.join("private/draft"),
            format!("{page}private footnote\n"),
        )
        .unwrap();
        commit(&app, "Outside the mission");
        let work = copy(&state, &web, "m-1", "w1").unwrap().folder;
        let top = work.parent().unwrap();
        std::fs::write(top.join("private/list"), "new sibling line\nanother line\n").unwrap();
        commit(top, "Update the private list");
        std::fs::write(work.join("a.txt"), "public change\n").unwrap();
        // Moving a page into the mission must not show what was cut from it.
        std::fs::remove_file(top.join("private/draft")).unwrap();
        std::fs::write(work.join("page"), page).unwrap();
        std::fs::create_dir(top.join("web-old")).unwrap();
        std::fs::write(top.join("web-old/a.txt"), "other folder\n").unwrap();
        commit(top, "Update both pages");
        let workers = BTreeMap::from([("w1".into(), work.to_string_lossy().into_owned())]);
        for relative in ["false", "true"] {
            run(top, &["config", "diff.relative", relative]);
            let text = describe(&web, &workers);
            assert!(text.contains("+public change"), "{text}");
            assert!(
                text.contains("+A page that can now be published."),
                "{text}"
            );
            assert!(text.contains("2\t1\tprivate/list"), "{text}");
            assert!(text.contains("1\t0\tweb-old/a.txt"), "{text}");
            for outside in [
                "sibling line",
                "another line",
                "other folder",
                "private footnote",
                "Update the private list",
                "Outside the mission",
            ] {
                assert!(!text.contains(outside), "{text}");
            }
        }
        // An older worker may have started before the mission moved into web.
        let root = BTreeMap::from([("w1".into(), top.to_string_lossy().into_owned())]);
        let text = describe(&web, &root);
        assert!(text.contains("2\t1\tprivate/list"), "{text}");
        assert!(!text.contains("sibling line"), "{text}");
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
