// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One local pass at a time. A preview writes nothing. Persist the intent
//! before moving a folder and never replay an interrupted removal.

mod activity;
mod rules;
mod worktrees;

use super::{No, Reply};
use crate::state::DaemonState;
use rules::{CACHES, Checkout, Rule};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::sync::{Mutex, oneshot};
use vapor_os::reclaim::{Candidate, inspect};
use vapor_proto::home::{HomeReply, Refusal};
use vapor_proto::reclaim::{Action, Cache, HOUR, Outcome, Project, Report, Run, Schedule};
use vapor_store::reclaim::{Job, Settings};

const MAX_PROJECTS: usize = 16;
const LIMIT: Duration = Duration::from_secs(120);
const UNAVAILABLE: &str = "Vapor couldn't read or save cleanup settings. Check vapor.db.";
const STOPPED: &str = "The check stopped. Run `vapor shepherd reclaim --status` before retrying.";
const CHANGED: &str = "The preview changed. Run the preview again with the same options.";
const ENOUGH: &str = "Free space meets the threshold.";
const PAUSED: &str = "The cleanup schedule changed.";
const INCOMPLETE: &str = "Vapor couldn't restore all sessions. Restart the daemon before cleanup.";

type Check<T> = Result<T, &'static str>;

#[derive(Debug, Default)]
pub(super) struct Monitor {
    busy: Arc<Mutex<()>>,
    missing_wrappers: std::sync::OnceLock<()>,
}

pub(crate) fn missing_wrappers(state: &DaemonState) {
    let _ = state.home_signal().reclaim.missing_wrappers.set(());
}

fn settings(state: &DaemonState) -> Check<Settings> {
    state
        .vapor_store()
        .map_err(|_| UNAVAILABLE)?
        .reclaim(&state.host_id().0)
        .map_err(|_| UNAVAILABLE)
}

fn save(state: &DaemonState, before: &Settings, after: &Settings) -> Check<()> {
    if !state
        .vapor_store()
        .map_err(|_| UNAVAILABLE)?
        .save_reclaim(&state.host_id().0, before, after)
        .map_err(|_| UNAVAILABLE)?
    {
        return Err(PAUSED);
    }
    Ok(())
}

fn status(state: &DaemonState, settings: Settings) -> Report {
    Report::Status {
        shepherd: crate::settings::shepherd_active(state).unwrap_or(false),
        automatic: settings.policy(),
        schedules: settings.jobs.into_iter().map(|job| job.schedule).collect(),
        last_apply: settings.last_apply,
        worktree_history: settings.worktree_history,
    }
}

fn pause(state: &DaemonState, directory: Option<&str>) -> Check<Report> {
    change(state, directory, true, true)
}

/// Pausing all cleanup also stops explicit schedules. Resuming automatic
/// checks never recreates one of those grants or removes another exclusion.
fn change(state: &DaemonState, directory: Option<&str>, paused: bool, all: bool) -> Check<Report> {
    let before = settings(state)?;
    let mut next = before.clone();
    let mut policy = before.policy();
    if let Some(dir) = directory {
        if !Path::new(dir).is_absolute() || dir.len() > 4096 || dir.chars().any(char::is_control) {
            return Err("Choose an absolute checkout path.");
        }
        if paused {
            policy.excluded.insert(dir.to_owned());
        } else {
            if before
                .jobs
                .iter()
                .any(|job| job.schedule.project.worktrees && job.schedule.project.directory == dir)
            {
                return Err(
                    "Pause the worktree schedule in this checkout before resuming automatic checks.",
                );
            }
            policy.excluded.remove(dir);
        }
    } else {
        policy.paused = paused;
        if !paused {
            policy.suspended = false;
        }
    }
    next.automatic = Some(policy);
    if all {
        next.jobs
            .retain(|j| directory.is_some_and(|p| p != j.schedule.project.directory));
    }
    next.pause_revision = before.pause_revision.checked_add(1).ok_or(UNAVAILABLE)?;
    save(state, &before, &next)?;
    Ok(status(state, next))
}

enum Target {
    Cache(&'static Rule),
    Worktree(Box<worktrees::Evidence>),
}

fn result(run: &mut Run, i: usize, outcome: Outcome, reason: Option<&str>) {
    let reason = reason.map(String::from);
    if run.project.worktrees {
        run.worktrees[i].outcome = outcome;
        run.worktrees[i].reason = reason;
    } else {
        run.caches[i].outcome = outcome;
        run.caches[i].reason = reason;
    }
}

struct Plan {
    run: Run,
    checkout: Checkout,
    ready: Vec<(Target, usize, Candidate)>,
}

impl Plan {
    /// Bind the decision to this host, policy, checkout, and each eligible
    /// file. Free space and the clock may change between preview and apply.
    fn id(&self, host: &str) -> Check<Option<String>> {
        if !self.run.caches.iter().any(|c| c.can_schedule)
            && !self.run.worktrees.iter().any(|w| w.can_schedule)
        {
            return Ok(None);
        }
        let mut digest = Sha256::new();
        digest.update(
            serde_json::to_vec(&(
                "shepherd-reclaim-v1",
                host,
                &self.run.project,
                self.checkout.identity,
                self.checkout.shared,
                &self.run.caches,
            ))
            .map_err(|_| CHANGED)?,
        );
        if self.run.project.worktrees {
            digest.update(serde_json::to_vec(&self.run.worktrees).map_err(|_| CHANGED)?);
        }
        for (_, _, candidate) in &self.ready {
            digest.update(candidate.fingerprint());
        }
        Ok(Some(format!("{:x}", digest.finalize())))
    }

    fn enroll(self, state: &DaemonState, before: &Settings, below_bytes: u64) -> Check<Report> {
        if below_bytes == 0 {
            return Err("Choose a positive free-space threshold.");
        }
        let mut next = before.clone();
        if next.jobs.len() >= MAX_PROJECTS {
            return Err("Pause a checkout first. Shepherd can watch up to 16 checkouts.");
        }
        if next.jobs.iter().any(|j| {
            j.schedule.project.worktrees == self.run.project.worktrees
                && (j.schedule.project.directory == self.run.project.directory
                    || j.checkout == self.checkout.identity)
        }) {
            return Err(
                "Run `vapor shepherd reclaim --pause --dir .` in that checkout before changing its schedule.",
            );
        }
        // A custom wait, threshold, or set of copies replaces the automatic
        // policy in this checkout, even after the last listed copy is gone.
        if self.run.project.worktrees {
            let mut policy = before.policy();
            policy.excluded.insert(self.run.project.directory.clone());
            next.automatic = Some(policy);
        }
        next.jobs.push(Job {
            checkout: self.checkout.identity,
            repository: self.checkout.shared,
            schedule: Schedule {
                project: self.run.project,
                worktrees: self
                    .run
                    .worktrees
                    .into_iter()
                    .filter(|w| w.can_schedule)
                    .map(|w| w.worktree)
                    .collect(),
                caches: self
                    .run
                    .caches
                    .into_iter()
                    .filter(|c| c.can_schedule)
                    .map(|c| c.relative)
                    .collect(),
                below_bytes,
                next_check_secs: DaemonState::now_secs().saturating_add(HOUR),
                last: None,
            },
        });
        save(state, before, &next)?;
        Ok(status(state, next))
    }
}

fn empty(project: Project, now: u64) -> Run {
    Run {
        automatic: false,
        project,
        checked_at_secs: now,
        available_bytes: None,
        after_bytes: None,
        caches: vec![],
        worktrees: vec![],
        reason: None,
    }
}

fn scan(
    state: &DaemonState,
    project: Project,
    now: u64,
    job: Option<&Job>,
    alive: &dyn Fn() -> Check<()>,
) -> Check<Plan> {
    if state.home_signal().reclaim.missing_wrappers.get().is_some() {
        return Err(INCOMPLETE);
    }
    let (checkout, space) = Checkout::open(&project)?;
    let cutoff_secs = now
        .checked_sub(u64::from(project.idle_days) * 24 * HOUR)
        .ok_or("Shepherd couldn't check the idle period. Check the system clock.")?;
    let cutoff = UNIX_EPOCH
        .checked_add(Duration::from_secs(cutoff_secs))
        .ok_or("Shepherd couldn't check the idle period. Check the system clock.")?;
    let mut run = empty(project, now);
    run.available_bytes = Some(space.available_bytes);
    if let Some(job) = job {
        if job.checkout != checkout.identity || job.repository != checkout.shared {
            return Err("The checkout changed. Pause this schedule and review the new checkout.");
        }
        if space.available_bytes >= job.schedule.below_bytes {
            run.reason = Some(ENOUGH.into());
            return Ok(Plan {
                checkout,
                run,
                ready: vec![],
            });
        }
    }
    if run.project.worktrees {
        return worktrees::scan(state, checkout, run, cutoff_secs, job, alive);
    }
    let root = &checkout.root;
    let idle = activity::idle(state, root, &checkout.repository);
    let mut ready = vec![];
    for rule in CACHES {
        alive()?;
        if job.is_some_and(|j| !j.schedule.caches.iter().any(|name| name == rule.0)) {
            continue;
        }
        let present = rule.present(root);
        if present == Ok(false) {
            continue;
        }
        let mut row = Cache {
            relative: rule.0.into(),
            outcome: Outcome::Skipped,
            reason: None,
            can_schedule: false,
            estimated_bytes: None,
        };
        let verified = present.and_then(|_| rule.confirm(root));
        row.can_schedule = verified.is_ok();
        match verified
            .and(idle)
            .and_then(|_| inspect(root, Path::new(rule.0), checkout.identity, cutoff))
        {
            Err(reason) => row.reason = Some(reason.into()),
            Ok(candidate) => {
                row.estimated_bytes = Some(candidate.bytes());
                row.outcome = Outcome::Eligible;
                ready.push((Target::Cache(rule), run.caches.len(), candidate));
            }
        }
        run.caches.push(row);
    }
    if run.caches.is_empty() {
        run.reason = Some("No supported caches found at this checkout root.".into());
    }
    Ok(Plan {
        checkout,
        run,
        ready,
    })
}

fn record(
    state: &DaemonState,
    current: &mut Settings,
    index: Option<usize>,
    run: &Run,
    was_suspended: bool,
) -> Check<()> {
    let mut next = current.clone();
    // A one-time manual removal can also leave the automatic scanner
    // looking at an unfinished operation. Only clear our own suspension.
    if run.project.worktrees && index.is_none() {
        let mut policy = next.policy();
        policy.suspended = was_suspended
            || run
                .outcomes()
                .any(|o| matches!(o, Outcome::Removing | Outcome::Stopped));
        next.automatic = Some(policy);
    }
    if let Some(i) = index {
        if run.project.worktrees && next.automatic.is_none() {
            // Remember a pre-upgrade custom schedule before it expires.
            next.automatic = Some(current.policy());
        }
        let schedule = &mut next.jobs[i].schedule;
        schedule.next_check_secs = run.checked_at_secs.saturating_add(HOUR);
        schedule.last = Some(run.clone());
        if run.project.worktrees {
            schedule.worktrees.retain(|w| {
                !run.worktrees
                    .iter()
                    .any(|r| r.outcome == Outcome::Removed && r.worktree == *w)
            });
            if schedule.worktrees.is_empty() {
                next.jobs.remove(i);
            }
        }
    }
    // A pause can remove a schedule while the directory is staged. Leave
    // the most recent intent visible even if we lose the final write.
    if run.outcomes().any(|outcome| {
        matches!(
            outcome,
            Outcome::Removing | Outcome::Removed | Outcome::Stopped
        )
    }) {
        next.last_apply = Some(run.clone());
        if run.project.worktrees {
            // Keep only the attempts, without duplicating every skipped path.
            let mut entry = run.clone();
            entry.worktrees.retain(|w| {
                matches!(
                    w.outcome,
                    Outcome::Removing | Outcome::Removed | Outcome::Stopped
                )
            });
            if next.worktree_history.first().is_some_and(|old| {
                old.project == entry.project
                    && old.checked_at_secs == entry.checked_at_secs
                    && old
                        .worktrees
                        .iter()
                        .all(|w| entry.worktrees.iter().any(|r| r.worktree == w.worktree))
            }) {
                next.worktree_history.remove(0);
            }
            next.worktree_history.insert(0, entry);
            next.worktree_history.truncate(16);
        }
    }
    save(state, current, &next)?;
    *current = next;
    Ok(())
}

fn apply(
    state: &DaemonState,
    mut current: Settings,
    index: Option<usize>,
    plan: Plan,
    alive: &dyn Fn() -> Check<()>,
) -> Check<Run> {
    let Plan {
        mut run,
        checkout,
        mut ready,
    } = plan;
    let was_suspended = current.policy().suspended;
    let below = index.map(|i| current.jobs[i].schedule.below_bytes);
    if below.is_some() {
        // Avoid a burst of I/O. Take at most one item per schedule each hour.
        ready.sort_by_key(|(_, _, c)| std::cmp::Reverse(c.bytes()));
        for (_, i, _) in ready.drain(ready.len().min(1)..) {
            result(
                &mut run,
                i,
                Outcome::Skipped,
                Some("The schedule removes one item per hour."),
            );
        }
    }
    for (target, i, candidate) in ready {
        alive()?;
        result(&mut run, i, Outcome::Removing, None);
        record(state, &mut current, index, &run, was_suspended)?;
        let check = |threshold: Option<u64>| {
            alive()?;
            let free = checkout.verify(&run.project)?;
            if threshold.is_some_and(|limit| free >= limit) {
                return Err(ENOUGH);
            }
            if run.automatic && !crate::settings::shepherd_active(state).unwrap_or(false) {
                return Err(PAUSED);
            }
            if settings(state)? != current {
                return Err(PAUSED);
            }
            alive()
        };
        let removed = match target {
            Target::Cache(rule) => candidate.apply(|| {
                rule.confirm(&checkout.root)?;
                activity::idle(state, &checkout.root, &checkout.repository)?;
                check(below)
            }),
            Target::Worktree(evidence) => {
                evidence.remove(state, &checkout, candidate, &|| check(below), &|| {
                    check(None)
                })
            }
        };
        match removed {
            Ok(()) => result(&mut run, i, Outcome::Removed, None),
            Err(why) => result(&mut run, i, Outcome::Stopped, Some(why)),
        }
        run.after_bytes = checkout.verify(&run.project).ok();
        record(state, &mut current, index, &run, was_suspended)?;
        if removed.is_err() {
            break;
        }
    }
    if run
        .outcomes()
        .all(|o| !matches!(o, Outcome::Removed | Outcome::Stopped))
    {
        record(state, &mut current, index, &run, was_suspended)?;
    }
    Ok(run)
}

fn manual(state: &DaemonState, action: Action, alive: &dyn Fn() -> Check<()>) -> Check<Report> {
    let project = match &action {
        Action::Preview { project }
        | Action::Apply { project, .. }
        | Action::Schedule { project, .. } => project.clone(),
        Action::Pause { directory } => return pause(state, directory.as_deref()),
        Action::Automatic { directory, paused } => {
            return change(state, directory.as_deref(), *paused, false);
        }
        Action::Status => return settings(state).map(|s| status(state, s)),
    };
    let before = settings(state)?;
    let plan = scan(state, project, DaemonState::now_secs(), None, alive)?;
    let id = plan.id(&state.host_id().0)?;
    alive()?;
    match action {
        Action::Preview { .. } => Ok(Report::Preview {
            run: plan.run,
            plan: id,
        }),
        Action::Schedule {
            plan: seen,
            below_bytes,
            ..
        } if id.as_ref() == Some(&seen) => plan.enroll(state, &before, below_bytes),
        Action::Apply { plan: seen, .. } if id.as_ref() == Some(&seen) => {
            if plan.ready.is_empty() {
                return Err("The preview has no eligible items.");
            }
            let run = apply(state, before, None, plan, alive)?;
            Ok(Report::Apply { run })
        }
        _ => Err(CHANGED),
    }
}

fn scheduled(
    state: &DaemonState,
    mut current: Settings,
    now: u64,
    alive: &dyn Fn() -> Check<()>,
) -> Check<()> {
    let Some((index, job)) = current
        .jobs
        .iter()
        .enumerate()
        .filter(|(_, j)| j.schedule.due(now))
        .min_by_key(|(_, j)| j.schedule.next_check_secs)
    else {
        return worktrees::automatic(state, current, now, alive);
    };
    let project = job.schedule.project.clone();
    match scan(state, project.clone(), now, Some(job), alive) {
        Ok(plan) => apply(state, current, Some(index), plan, alive).map(drop),
        Err(why) => {
            let mut run = empty(project, now);
            run.reason = Some(why.into());
            record(state, &mut current, Some(index), &run, false)
        }
    }
}

// A stalled mount must not keep the runtime alive or allow another
// concurrent scan. The detached thread keeps the permit until it exits.
async fn worker<T: Send + 'static>(
    state: &DaemonState,
    work: impl FnOnce(DaemonState, &dyn Fn() -> Check<()>) -> Check<T> + Send + 'static,
) -> Check<T> {
    let permit = state
        .home_signal()
        .reclaim
        .busy
        .clone()
        .try_lock_owned()
        .map_err(|_| "Shepherd is checking a checkout. Try again when it finishes.")?;
    let (tx, rx) = oneshot::channel();
    let state = state.clone();
    let deadline = Instant::now() + LIMIT;
    std::thread::Builder::new()
        .spawn(move || {
            let result = work(state, &|| {
                if tx.is_closed() || Instant::now() >= deadline {
                    Err(STOPPED)
                } else {
                    Ok(())
                }
            });
            drop(permit);
            let _ = tx.send(result);
        })
        .map_err(|_| STOPPED)?;
    tokio::time::timeout(LIMIT, rx)
        .await
        .map_err(|_| STOPPED)?
        .map_err(|_| STOPPED)?
}

pub(super) async fn act(state: &DaemonState, action: Action) -> Reply {
    // Status and pause must remain available even during a slow scan.
    let result = if matches!(
        action,
        Action::Status | Action::Pause { .. } | Action::Automatic { paused: true, .. }
    ) {
        let state = state.clone();
        crate::blocking::run(move || manual(&state, action, &|| Ok(())))
            .await
            .unwrap_or(Err(STOPPED))
    } else {
        worker(state, move |state, alive| manual(&state, action, alive)).await
    };
    result
        .map(|report| HomeReply::Reclaim {
            report: Box::new(report),
        })
        .map_err(|why| No::new(Refusal::Failed, why))
}

pub(crate) async fn run(state: DaemonState) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let copy = state.clone();
        let Ok(Ok(current)) = crate::blocking::run(move || settings(&copy)).await else {
            continue;
        };
        let now = DaemonState::now_secs();
        if current.jobs.iter().any(|j| j.schedule.due(now)) || current.policy().due(now) {
            let _ = worker(&state, move |state, alive| {
                scheduled(&state, current, now, alive)
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests;
