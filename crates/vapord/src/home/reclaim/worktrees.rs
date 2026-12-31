// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Shepherd checks session worktrees automatically or from a manual plan.
//! Both paths retain the branch and verify the exact checkout before removal.

use super::{CHANGED, Check, Checkout, Plan, Target, activity};
use crate::shepherd_sweep::{detect_base_ref, filter_overrides, git_command};
use crate::state::DaemonState;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_os::private_file::{directory_identity, open_regular};
use vapor_os::reclaim::{Candidate, inspect_registration, inspect_worktree};
use vapor_proto::reclaim::{DEFAULT_DAYS, HOUR, Outcome, Project, Run, Worktree, WorktreeResult};
use vapor_proto::{LANDING_FACET, TaskState, missions};
use vapor_store::reclaim::{Job, Settings};

const MAX_COPIES: usize = 16;

const UNKNOWN: &str = "Shepherd couldn't verify this linked checkout.";
const BUSY: &str = "A session, mission, or open pull request uses this worktree.";
const MERGE: &str = "Shepherd couldn't verify a merge of this exact commit.";
const DIRTY: &str = "The worktree has changes, ignored files, or an incomplete index.";
const WAIT: &str = "Waiting for the idle period after the session, merge, and last change.";
const REGISTRATION: &str =
    "Inspect the worktree registration with `git worktree list` before retrying.";

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn git(root: &Path, args: &[&str]) -> Check<String> {
    git_command(root, args, deadline(), true).map_err(|_| UNKNOWN)
}

fn require(ok: bool, why: &'static str) -> Check<()> {
    ok.then_some(()).ok_or(why)
}

// Treat every extra field (including locked, detached, or prunable) as
// grounds to skip. Git puts the primary checkout first, even when detached.
fn listed(main: &Checkout) -> Check<BTreeMap<String, Worktree>> {
    let list = git(&main.root, &["worktree", "list", "--porcelain", "-z"])?;
    parse_list(main, &list)
}

fn parse_list(main: &Checkout, list: &str) -> Check<BTreeMap<String, Worktree>> {
    let mut records = list.strip_suffix("\0\0").ok_or(UNKNOWN)?.split("\0\0");
    let primary = records
        .next()
        .and_then(|r| r.split('\0').next())
        .and_then(|p| p.strip_prefix("worktree "))
        .ok_or(UNKNOWN)?;
    require(
        main.root == Path::new(primary) && main.repository == main.root.join(".git"),
        "Run `vapor shepherd reclaim --worktrees` from the main checkout.",
    )?;
    let mut copies = BTreeMap::new();
    for record in records {
        let mut fields = record.split('\0');
        let directory = fields
            .next()
            .and_then(|p| p.strip_prefix("worktree "))
            .ok_or(UNKNOWN)?;
        let head = fields
            .next()
            .and_then(|h| h.strip_prefix("HEAD "))
            .unwrap_or_default();
        let branch = fields
            .next()
            .and_then(|b| b.strip_prefix("branch refs/heads/"))
            .unwrap_or_default();
        let valid = fields.next().is_none()
            && !branch.is_empty()
            && !branch.starts_with("vapor/")
            && matches!(head.len(), 40 | 64)
            && head.bytes().all(|c| c.is_ascii_hexdigit());
        let copy = Worktree {
            directory: directory.into(),
            branch: if valid { branch.into() } else { String::new() },
            head: head.into(),
            fingerprint: String::new(),
        };
        require(copies.insert(directory.to_owned(), copy).is_none(), UNKNOWN)?;
    }
    Ok(copies)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    id: String,
    direct_start: Option<u64>,
    updated: u64,
    ended: bool,
}

// Copy paths under the task lock. Resolve subfolders and aliases outside it.
fn sessions(state: &DaemonState) -> Check<BTreeMap<PathBuf, Vec<Owner>>> {
    let rows = state
        .with_tasks(|tasks| {
            tasks
                .records()
                .filter(|t| crate::home::sessions::is_here(state, t))
                .map(|t| {
                    (
                        PathBuf::from(&t.cwd),
                        Owner {
                            id: t.id.clone(),
                            direct_start: (t.created_at_secs > 0).then_some(t.created_at_secs),
                            updated: t.updated_at_secs,
                            ended: t.host_id.as_ref() == Some(state.host_id())
                                && t.state == TaskState::Exited
                                && t.attention.is_none()
                                && !t.facets.contains_key(missions::FACET)
                                && t.updated_at_secs >= t.created_at_secs
                                && t.updated_at_secs > 0,
                        },
                    )
                })
                .collect::<Vec<_>>()
        })
        .ok_or(UNKNOWN)?;
    let mut result = BTreeMap::<PathBuf, Vec<Owner>>::new();
    let mut roots = BTreeMap::new();
    for (cwd, mut owner) in rows {
        if cwd.is_absolute() {
            let (dot, direct) = roots.entry(cwd.clone()).or_insert_with(|| {
                let dot = vapor_os::paths::dot_git(&cwd).ok().flatten();
                let direct = dot.is_some()
                    && cwd
                        .canonicalize()
                        .is_ok_and(|p| p.as_os_str() == cwd.as_os_str());
                (dot, direct)
            });
            if let Some(root) = dot.as_deref().and_then(Path::parent) {
                // Aliases can veto removal, but a link may have been
                // redirected since the session used it.
                if !*direct || !cwd.starts_with(root) {
                    owner.direct_start = None;
                }
                result.entry(root.into()).or_default().push(owner);
            }
        }
    }
    for owners in result.values_mut() {
        owners.sort_by(|a, b| a.id.cmp(&b.id));
    }
    Ok(result)
}

// Sweep can suggest a likely base by name. Removal needs the recorded
// remote default, or the primary checkout's own branch in a local repo.
fn merge_target(root: &Path) -> Check<String> {
    const BASE: &str = "Shepherd couldn't verify the default branch for this checkout.";
    let remotes = git(root, &["remote"])?;
    let target = if remotes.is_empty() {
        let head = git(root, &["symbolic-ref", "--no-recurse", "HEAD"]).map_err(|_| BASE)?;
        require(
            matches!(head.as_str(), "refs/heads/main\n" | "refs/heads/master\n"),
            BASE,
        )?;
        head
    } else {
        require(remotes.lines().any(|r| r == "origin"), BASE)?;
        let head = git(
            root,
            &["symbolic-ref", "--no-recurse", "refs/remotes/origin/HEAD"],
        )
        .map_err(|_| BASE)?;
        require(head.starts_with("refs/remotes/origin/"), BASE)?;
        head
    };
    Ok(target.strip_suffix('\n').ok_or(BASE)?.to_owned())
}

// Local commit dates can predate the merge. Require the base to contain
// the tip both today and in its own reflog at the idle cutoff. Git warns
// when it substitutes its oldest entry for missing history.
fn merged(
    state: &DaemonState,
    main: &Checkout,
    tree: &Worktree,
    owners: &[Owner],
    cutoff: u64,
) -> Check<bool> {
    let db = state.vapor_store().map_err(|_| UNKNOWN)?;
    let host = &state.host_id().0;
    let mut landed = false;
    let mut old = true;
    require(!owners.is_empty(), UNKNOWN)?;
    for owner in owners {
        require(owner.ended, BUSY)?;
        let task = state.get_task(&owner.id).ok_or(UNKNOWN)?;
        require(
            task.updated_at_secs == owner.updated && task.state == TaskState::Exited,
            BUSY,
        )?;
        old &= owner.updated <= cutoff;
        if task.facets.contains_key(LANDING_FACET) {
            let landing = task.landing().ok_or(MERGE)?;
            let row = db
                .landing_for_pr(host, &landing.repo, landing.pr)
                .map_err(|_| MERGE)?
                .ok_or(MERGE)?;
            require(
                crate::landing::merged_head(&row, &owner.id, &landing).as_ref() == Some(&tree.head)
                    && row.updated > 0
                    && row.next_poll.is_none()
                    && row.cancel_requested.is_none(),
                MERGE,
            )?;
            old &= row.updated <= cutoff;
            landed = true;
        }
    }
    let tracked = db.tracked_prs_list(host, 1025).map_err(|_| UNKNOWN)?;
    require(
        tracked.iter().take_while(|p| p.state == "open").count() <= 1024,
        UNKNOWN,
    )?;
    for pr in tracked.iter().filter(|p| p.state == "open") {
        require(
            pr.head_sha != tree.head
                && !owners
                    .iter()
                    .any(|o| pr.origin_session.as_ref() == Some(&o.id)),
            BUSY,
        )?;
    }
    let base = if landed {
        // The saved landing proves the exact commit independently. Use the
        // sweep's likely base only as a reason to keep a default branch.
        detect_base_ref(&main.root, deadline())
            .map_err(|_| MERGE)?
            .ok_or(MERGE)?
    } else {
        merge_target(&main.root)?
    };
    require(
        base != format!("refs/heads/{}", tree.branch)
            && base != format!("refs/remotes/origin/{}", tree.branch),
        MERGE,
    )?;
    if !landed {
        let ancestor = |base: &str| {
            git(
                &main.root,
                &["merge-base", "--is-ancestor", &tree.head, base],
            )
            .is_ok()
        };
        require(ancestor(&base), MERGE)?;
        require(
            git(&main.root, &["reflog", "exists", &base]).is_ok(),
            "Shepherd needs the default branch's local reflog to verify the merge date.",
        )?;
        let at = format!("{base}@{{{}}}", vapor_os::time::rfc3339(cutoff));
        old &= ancestor(&at);
    }
    Ok(old)
}

// Check both Git pointers, including while the working files are staged.
fn registration(main: &Checkout, at: &Path, location: &Path) -> Check<PathBuf> {
    let admin = git(at, &["rev-parse", "--absolute-git-dir"])?;
    let admin = PathBuf::from(admin.strip_suffix('\n').ok_or(UNKNOWN)?);
    require(
        admin.parent() == Some(main.repository.join("worktrees").as_path())
            && admin.canonicalize().ok().as_ref() == Some(&admin)
            && activity::repository(at)?.as_ref() == Some(&main.repository)
            && git(at, &["rev-parse", "--show-toplevel"])? == format!("{}\n", at.display()),
        UNKNOWN,
    )?;
    let mut gitdir = String::new();
    open_regular(&admin.join("gitdir"))
        .and_then(|f| f.take(4097).read_to_string(&mut gitdir))
        .map_err(|_| UNKNOWN)?;
    require(gitdir.len() <= 4096, UNKNOWN)?;
    require(
        gitdir.strip_suffix('\n').unwrap_or(&gitdir)
            == location.join(".git").to_str().ok_or(UNKNOWN)?,
        UNKNOWN,
    )?;
    Ok(admin)
}

fn clean(at: &Path, tree: &Worktree) -> Check<Vec<String>> {
    let branch = git(at, &["symbolic-ref", "--no-recurse", "HEAD"])?;
    require(
        branch == format!("refs/heads/{}\n", tree.branch)
            && git(at, &["rev-parse", "--verify", "HEAD^{commit}"])? == format!("{}\n", tree.head),
        CHANGED,
    )?;
    let (filters, _) = filter_overrides(at, deadline(), true).map_err(|_| UNKNOWN)?;
    let mut args = vec![
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.ignoreStat=false",
    ];
    for key in &filters {
        args.extend(["-c", key]);
    }
    args.extend([
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--ignored=matching",
        "--ignore-submodules=all",
    ]);
    require(git(at, &args)?.is_empty(), DIRTY)?;
    let index = git(at, &["ls-files", "-v", "--stage", "-z"])?;
    let mut names = vec![];
    for item in index.split_terminator('\0') {
        let (fields, name) = item.split_once('\t').ok_or(DIRTY)?;
        // Skip assume-unchanged, sparse entries, unmerged stages, links,
        // and submodules. Never recurse into a second Git configuration.
        require(
            (fields.starts_with("H 100644 ") || fields.starts_with("H 100755 "))
                && fields.ends_with(" 0"),
            DIRTY,
        )?;
        names.push(name.to_owned());
    }
    Ok(names)
}

pub(super) struct Evidence {
    tree: Worktree,
    owners: Vec<Owner>,
    admin: PathBuf,
    metadata: Candidate,
    cutoff: u64,
}

fn inspect(
    state: &DaemonState,
    main: &Checkout,
    tree: &mut Worktree,
    owners: &[Owner],
    cutoff: u64,
) -> Check<(Candidate, Evidence, bool)> {
    let at = Path::new(&tree.directory);
    require(
        !tree.branch.is_empty(),
        "Shepherd requires an unlocked linked worktree on an ordinary branch.",
    )?;
    require(
        at.is_absolute()
            && at.canonicalize().as_deref().is_ok_and(|p| p == at)
            && !at.starts_with(&main.root)
            && !main.root.starts_with(at)
            && !tree.directory.chars().any(char::is_control)
            && !at
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(".vapor-reclaim-")),
        UNKNOWN,
    )?;
    let identity =
        directory_identity(&at.symlink_metadata().map_err(|_| UNKNOWN)?).ok_or(UNKNOWN)?;
    require(
        identity.0 == main.identity.0,
        "The worktree is on another volume.",
    )?;
    let admin = registration(main, at, at)?;
    let old = merged(state, main, tree, owners, cutoff)?;
    let names = clean(at, tree)?;
    let files = names.iter().map(String::as_str).collect::<Vec<_>>();
    let candidate = inspect_worktree(at, identity, &files)?;
    let metadata = inspect_registration(&admin)?;
    let mut digest = Sha256::new();
    digest.update(metadata.fingerprint());
    digest.update(candidate.fingerprint());
    digest.update(admin.as_os_str().as_encoded_bytes());
    for owner in owners {
        digest.update([0]);
        digest.update(&owner.id);
        digest.update(owner.updated.to_le_bytes());
    }
    tree.fingerprint = format!("{:x}", digest.finalize());
    let ready = old && metadata.latest_secs().max(candidate.latest_secs()) <= cutoff;
    Ok((
        candidate,
        Evidence {
            tree: tree.clone(),
            owners: owners.to_vec(),
            admin,
            metadata,
            cutoff,
        },
        ready,
    ))
}

// [shepherd.disk] Visit only worktrees recorded by local, ended sessions.
// Bound each pass and advance before inspection so a slow or permanently
// busy checkout does not keep every later checkout out of the rotation.
pub(super) fn automatic(
    state: &DaemonState,
    current: Settings,
    now: u64,
    alive: &dyn Fn() -> Check<()>,
) -> Check<()> {
    let mut policy = current.policy();
    if !policy.due(now)
        || state.home_signal().reclaim.missing_wrappers.get().is_some()
        || !crate::settings::shepherd_active(state).unwrap_or(false)
    {
        return Ok(());
    }
    let Some(cutoff) = now.checked_sub(u64::from(DEFAULT_DAYS) * 24 * HOUR) else {
        return Ok(());
    };
    alive()?;
    let copies = sessions(state)?
        .into_iter()
        .filter(|(at, owners)| {
            owners.iter().all(|o| o.ended && o.updated <= cutoff)
                && owners.iter().any(|o| o.direct_start.is_some())
                && at
                    .join(".git")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
        })
        .collect::<Vec<_>>();
    let count = copies.len().min(MAX_COPIES);
    let mut next = current.clone();
    let start = current.scan_start % copies.len().max(1);
    // A timeout at the beginning of each batch must not strand all the
    // paths behind it. Skip a full batch only after inspecting it.
    next.scan_start = start + 1;
    policy.next_check_secs = now.saturating_add(HOUR);
    next.automatic = Some(policy);
    alive()?;
    super::save(state, &current, &next)?;
    for (at, owners) in copies.iter().cycle().skip(start).take(count) {
        alive()?;
        if let Ok(plan) = automatic_plan(state, &next, at, owners, now, cutoff) {
            return super::apply(state, next, None, plan, alive).map(drop);
        }
    }
    if copies.len() > count {
        alive()?;
        let mut advanced = next.clone();
        advanced.scan_start = start + count;
        super::save(state, &next, &advanced)?;
    }
    Ok(())
}

fn automatic_plan(
    state: &DaemonState,
    settings: &Settings,
    at: &Path,
    owners: &[Owner],
    now: u64,
    cutoff: u64,
) -> Check<Plan> {
    let repository = activity::repository(at)?.ok_or(UNKNOWN)?;
    require(repository.ends_with(".git"), UNKNOWN)?;
    let root = repository.parent().and_then(Path::to_str).ok_or(UNKNOWN)?;
    let policy = settings.automatic.as_ref().ok_or(UNKNOWN)?;
    require(
        !policy.excluded.contains(root) && !policy.excluded.contains(at.to_str().ok_or(UNKNOWN)?),
        super::PAUSED,
    )?;
    let project = Project {
        directory: root.into(),
        idle_days: DEFAULT_DAYS,
        worktrees: true,
    };
    let (checkout, space) = Checkout::open(&project)?;
    require(checkout.repository == repository, CHANGED)?;
    require(
        !settings.jobs.iter().any(|job| {
            job.schedule.project.worktrees
                && (job.repository == checkout.shared || job.checkout == checkout.identity)
        }),
        super::PAUSED,
    )?;
    activity::idle(state, at, &repository)?;
    let mut tree = listed(&checkout)?
        .remove(at.to_str().ok_or(UNKNOWN)?)
        .ok_or(UNKNOWN)?;
    let (candidate, evidence, old) = inspect(state, &checkout, &mut tree, owners, cutoff)?;
    require(old, WAIT)?;
    // A restart can record an exit after a new checkout reused this
    // path. Both Git pointers must predate the same session's start.
    // Commits made during that session can update HEAD.
    require(
        owners.iter().any(|owner| {
            owner.direct_start.is_some_and(|start| {
                candidate.unchanged_by(c".git", start)
                    && evidence.metadata.unchanged_by(c"gitdir", start)
                    && evidence.metadata.unchanged_by(c"HEAD", owner.updated)
            })
        }),
        CHANGED,
    )?;
    let mut run = super::empty(project, now);
    run.automatic = true;
    run.available_bytes = Some(space.available_bytes);
    run.worktrees.push(WorktreeResult {
        worktree: tree,
        can_schedule: false,
        outcome: Outcome::Eligible,
        reason: None,
        estimated_bytes: Some(candidate.bytes()),
    });
    Ok(Plan {
        run,
        checkout,
        ready: vec![(Target::Worktree(Box::new(evidence)), 0, candidate)],
    })
}

pub(super) fn scan(
    state: &DaemonState,
    checkout: Checkout,
    mut run: Run,
    cutoff: u64,
    job: Option<&Job>,
    alive: &dyn Fn() -> Check<()>,
) -> Check<Plan> {
    let mut copies = listed(&checkout)?;
    let sessions = sessions(state)?;
    let mut ready = vec![];
    // Bound the number of in-memory filesystem snapshots in one pass.
    let mut reviewed = 0;
    if let Some(job) = job {
        let approved = &job.schedule.worktrees;
        copies.retain(|dir, _| approved.iter().any(|w| w.directory == *dir));
        for w in approved {
            if !copies.contains_key(&w.directory) {
                run.worktrees.push(WorktreeResult {
                    worktree: w.clone(),
                    can_schedule: false,
                    outcome: Outcome::Skipped,
                    reason: Some(CHANGED.into()),
                    estimated_bytes: None,
                });
            }
        }
    }
    for (dir, tree) in copies {
        alive()?;
        let at = Path::new(&dir);
        let owners = sessions.get(at).map(Vec::as_slice).unwrap_or_default();
        if owners.is_empty() && job.is_none() {
            continue;
        }
        let mut row = WorktreeResult {
            worktree: tree,
            can_schedule: false,
            outcome: Outcome::Skipped,
            reason: None,
            estimated_bytes: None,
        };
        if reviewed == MAX_COPIES {
            run.reason = Some(
                "The preview covers up to 16 copies. Run it again after cleanup to check the rest."
                    .into(),
            );
            break;
        }
        let check = activity::idle(state, at, &checkout.repository)
            .and_then(|_| inspect(state, &checkout, &mut row.worktree, owners, cutoff));
        match check {
            Err(why) => row.reason = Some(why.into()),
            Ok(_) if job.is_some_and(|j| !j.schedule.worktrees.contains(&row.worktree)) => {
                row.reason = Some(CHANGED.into())
            }
            Ok((candidate, evidence, old)) => {
                row.estimated_bytes = Some(candidate.bytes());
                reviewed += 1;
                row.can_schedule = true;
                if old {
                    row.outcome = Outcome::Eligible;
                    ready.push((
                        Target::Worktree(Box::new(evidence)),
                        run.worktrees.len(),
                        candidate,
                    ));
                } else {
                    row.reason = Some(WAIT.into());
                }
            }
        }
        run.worktrees.push(row);
    }
    if run.worktrees.is_empty() {
        run.reason = Some("No linked worktrees with a local session found.".into());
    }
    Ok(Plan {
        run,
        checkout,
        ready,
    })
}

impl Evidence {
    pub(super) fn remove(
        self,
        state: &DaemonState,
        main: &Checkout,
        candidate: Candidate,
        check: &dyn Fn() -> Check<()>,
        finish: &dyn Fn() -> Check<()>,
    ) -> Check<()> {
        let tree = &self.tree;
        let at = Path::new(&tree.directory);
        let stage = at.with_file_name(format!(
            ".vapor-reclaim-{}",
            at.file_name().and_then(|n| n.to_str()).ok_or(UNKNOWN)?
        ));
        let mut staged = false;
        candidate.apply(|| {
            check()?;
            let location = if staged { &stage } else { at };
            if !staged {
                require(sessions(state)?.get(at) == Some(&self.owners), CHANGED)?;
            }
            require(registration(main, location, at)? == self.admin, CHANGED)?;
            clean(location, tree)?;
            require(merged(state, main, tree, &self.owners, self.cutoff)?, WAIT)?;
            self.metadata.verify()?;
            activity::idle(state, at, &main.repository)?;
            check()?;
            staged = true;
            Ok(())
        })?;
        // Git's path-based remove could delete a new checkout in the gap
        // after staging. Unlink only the recorded, unchanged registration.
        // Removing the files can itself restore the free-space reserve.
        // Finish this registration even then. A pause stops the run.
        self.metadata
            .apply(|| {
                finish()?;
                require(
                    at.symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
                    REGISTRATION,
                )
            })
            .map_err(|_| REGISTRATION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn main_checkout() -> Checkout {
        Checkout {
            root: "/app".into(),
            repository: "/app/.git".into(),
            identity: (1, 1),
            shared: (1, 2),
        }
    }

    // [shepherd.disk]
    #[test]
    fn missing_primary_or_duplicate_registration_never_names_a_target() {
        let main = main_checkout();
        let linked = "worktree /app-two\0HEAD deadbeef\0detached\0\0";
        assert!(parse_list(&main, linked).is_err());
        assert!(parse_list(&main, &format!("worktree /app\0\0{linked}{linked}")).is_err());
        assert!(parse_list(&main, "worktree /app\0").is_err());
    }

    proptest! {
        // [shepherd.disk]
        #[test]
        fn a_lock_or_unknown_field_keeps_the_checkout(extra in "[^\\x00]{1,80}") {
            let main=main_checkout();
            let list=format!("worktree /app\0\0worktree /copy\0HEAD {}\0branch refs/heads/topic", "a".repeat(40));
            let normal=parse_list(&main,&format!("{list}\0\0")).unwrap(); prop_assert_eq!(normal["/copy"].branch.as_str(),"topic");
            let records=parse_list(&main,&format!("{list}\0{extra}\0\0")).unwrap();
            prop_assert!(records["/copy"].branch.is_empty());
        }
    }
}
