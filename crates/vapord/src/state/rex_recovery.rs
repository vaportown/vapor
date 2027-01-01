// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Goes on with a session whose program ended without a word. After a restart Rex starts it again
//! in its pane, and its new wrapper claims the record here. Where Rex doesn't, Vapor opens it
//! again. The record keeps its history and marks. The new wrapper gets a fresh inbox and
//! approval instance.

use super::DaemonState;
use crate::home::actions::{self, Ended};
use crate::home::needs::lost::{self, pending};
use std::io;
use vapor_proto::{
    AdoptSessionRequest, AttentionKind, LOST_FACET, REX_RECOVERY_LIMIT as STOPPED, TaskRecord,
    TaskState,
};
use vapor_providers::interrupted::CONTINUE_PROMPT;
pub(super) use vapor_providers::rex_recovery::eligible;
use vapor_providers::rex_recovery::{
    Checkpoint, Claim, Pane, Recovery, Server, View, competing, reference,
};

// The task outlives both the wrapper ID and its checkpoint. Keep the last three
// automatic openings with it so the same limit applies after a daemon restart.
const RECOVERIES: &str = "vapor.recoveries";
const LIMIT: usize = 3;
const WINDOW: u64 = 10 * 60;

fn recent(task: &TaskRecord, now: u64) -> Vec<u64> {
    task.facets
        .get(RECOVERIES)
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_u64())
        .filter(|at| now.saturating_sub(*at) < WINDOW)
        .collect()
}

/// Use the time of the loss even if the daemon was away for the rest of the window.
fn exhausted(task: &TaskRecord) -> bool {
    task.facets
        .get(LOST_FACET)
        .and_then(|lost| lost["at"].as_u64())
        .is_some_and(|at| recent(task, at).len() >= LIMIT)
}

fn record_recovery(task: &mut TaskRecord, now: u64) -> bool {
    let mut times = recent(task, now);
    if times.len() >= LIMIT {
        return false;
    }
    times.push(now);
    task.facets.insert(RECOVERIES.into(), times.into());
    true
}

fn automatic(task: &TaskRecord, key: &str) -> bool {
    pending(task)
        && task
            .session_id
            .as_ref()
            .is_some_and(|run| reference(run) == key)
}

/// The 0.7.35 service retained a lost Claude terminal with only the time
/// of the loss. Rex can restore that exact terminal after an upgrade. A
/// later decision or a refusal has other fields and stays in effect.
fn retained_terminal(task: &TaskRecord, item: &Checkpoint) -> bool {
    task.origin == vapor_proto::TaskOrigin::Terminal
        && task.attention.is_none()
        && item.earlier_terminal.as_deref() == Some(task.id.as_str())
        && task.resumable_conversation() == Some(item.conversation.as_str())
        && task.facets.get(LOST_FACET).is_some_and(|lost| {
            lost.as_object().is_some_and(|fields| fields.len() == 1) && lost["at"].is_u64()
        })
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "The saved session changed, ended, or has another owner.",
    )
}

impl DaemonState {
    pub(crate) async fn claim_rex_restore(&self, req: Claim) -> io::Result<bool> {
        let _resume = self.inner.runtime.conversation_resume_lock.lock().await;
        let state = self.clone();
        let (original, task, allowed) = {
            let _persist = self.inner.tasks_persist_lock.lock().await;
            crate::blocking::run(move || {
                let files = Recovery::new(&state.effective_home_dir());
                let item = files.get(&req.reference).ok_or_else(conflict)?;
                if req.pid == 0
                    || item.host != *state.host_id()
                    || req.digest != item.digest()
                    || !vapor_proto::dispatch::usable_launch_id(&req.session.0)
                    || !vapor_proto::dispatch::usable_launch_id(&req.block)
                    || !item.processes_gone()
                {
                    return Err(conflict());
                }
                let (view, pane) = state.confirm_rex_pane(&item, &req).ok_or_else(conflict)?;
                // Refuse a prohibited restore before spending the checkpoint.
                crate::home::connections::unbound(&state, &item.cwd)
                    .map_err(|no| io::Error::new(io::ErrorKind::PermissionDenied, no.1))?;
                let after_upgrade = item.after_upgrade(&req.block, &view.server);
                let db = state.vapor_store()?;
                let mut tasks = state.inner.tasks.write().map_err(|_| conflict())?;
                let id = tasks
                    .id_for_session(&item.session.0)
                    .or_else(|| item.earlier_terminal.clone())
                    .ok_or_else(conflict)?;
                let mut prior = tasks.get(&id);
                let fresh_id = format!("session-{}", req.session.0);
                if !prior.as_ref().map_or(after_upgrade, |t| eligible(t, &item))
                    || tasks.archiving_sessions.contains(&id)
                    || tasks.controlling_panes.contains(&item.block)
                    || req.session == item.session
                    || tasks.id_for_session(&req.session.0).is_some()
                    || tasks.get(&fresh_id).is_some()
                    || tasks.records().any(|other| competing(other, &item, &id))
                {
                    return Err(conflict());
                }
                let now = Self::now_secs();
                if let Some(task) = &mut prior {
                    if matches!(
                        actions::ended(task),
                        Some(Ended::Closed | Ended::GroupClosed)
                    ) && files.signal_that_ended(&item).is_none()
                    {
                        return Err(conflict());
                    }
                    if exhausted(task) || !record_recovery(task, now) {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, STOPPED));
                    }
                    if task.state == TaskState::Failed
                        && !pending(task)
                        && !(after_upgrade && retained_terminal(task, &item))
                    {
                        return Err(conflict());
                    }
                }
                tasks.allow_pane_registration(Some(&req.block), Some(&id))?;
                // The new wrapper may end before it saves a record. Then this one brings the session
                // back, and it says that no turn was under way, because none may run twice.
                let birth = vapor_os::peer::process_birth(req.pid).ok_or_else(conflict)?;
                let approved = prior
                    .as_ref()
                    .is_some_and(|task| approvals_enabled(task, &db));
                let mut run = Checkpoint {
                    session: req.session.clone(),
                    server: Some(view.server),
                    wrapper: req.pid,
                    wrapper_birth: birth,
                    working: false,
                    saved: now,
                    earlier_terminal: None,
                    ..item.clone()
                };
                if !approved {
                    run.options.turn_off_approvals();
                }
                files.save(&run).map_err(|_| conflict())?;
                let settings = files.consume(&item).map_err(|_| conflict())?;
                let allowed = settings.continue_work
                    && approved
                    && prior.as_ref().is_some_and(|task| had_work(task, &item));
                // The earlier service can discard a terminal while Rex is closed.
                // Reserve the conversation under a new registration before releasing
                // the lock. Never resurrect the deleted row or infer work from it.
                let mut task = if let Some(task) = prior {
                    task
                } else {
                    // Off could have arrived after the last checkpoint. The new
                    // registration has no verified setting. Start it with Off
                    // before any wrapper or approval hook can use the new ID.
                    let created_at_secs = Self::now_secs();
                    let subject = vapor_proto::session_approval::Subject {
                        host_id: item.host.0.clone(),
                        task_id: fresh_id,
                        created_at_secs,
                        session_id: req.session.0.clone(),
                    };
                    if !matches!(
                        db.change_session_approval(&subject, 1, false),
                        Ok(Some((_, false)))
                    ) {
                        return Err(conflict());
                    }
                    tasks.adopt_with_title(
                        &AdoptSessionRequest {
                            pid: req.pid,
                            host_id: Some(item.host.clone()),
                            session_id: req.session.clone(),
                            account_id: item.account.clone(),
                            provider: item.provider,
                            cwd: item.cwd.clone(),
                            rex_session: Some(pane.session.clone()),
                            rex_block: Some(req.block.clone()),
                            native_session_id: Some(item.conversation.clone()),
                        },
                        Some(item.host.clone()),
                        None,
                        created_at_secs,
                        item.provider.as_str().to_owned(),
                    )
                };
                if !task.facets.contains_key(RECOVERIES) {
                    // The earlier service had already discarded this task.
                    record_recovery(&mut task, now);
                }
                reopen(&mut task, req, pane, &item);
                tasks.upsert(task.clone());
                tasks.flush(&db, Self::now_secs())?;
                Ok((item, task, allowed))
            })
            .await
            .map_err(io::Error::other)??
        };
        self.publish_if_present(task);
        // A quick restart can beat both the PID sweep and lease expiry.
        // Requests from the dead wrapper cannot carry into the new one.
        {
            let _order = self.approval_order();
            let closed = self.inner.runtime.approvals.settle_open(
                &original.session.0,
                Self::now_secs(),
                vapor_events::Trust::Internal,
            );
            self.publish_withdrawals(
                closed,
                vapor_events::Origin::INTERNAL,
                self.event_log()
                    .session_record(&original.session.0)
                    .as_deref(),
            );
        }
        let leases = self
            .inner
            .ledger
            .read()
            .await
            .snapshot(Self::now_secs())
            .leases;
        for lease in leases
            .into_iter()
            .filter(|l| l.session_id == original.session)
        {
            self.release_lease(lease.token).await?;
        }
        Ok(allowed)
    }

    fn confirm_rex_pane(&self, item: &Checkpoint, req: &Claim) -> Option<(View, Pane)> {
        let mut view = self.inner.rex_client.recovery_view(&req.block)?;
        let pane = view.pane.take()?;
        let ours = pane.foreground == Some(req.pid) && item.admits(&req.block, &view.server);
        ours.then_some((view, pane))
    }

    /// Record the attempt in the same write as the opening key. A person can always
    /// reopen from Closed or from an item after automatic recovery has stopped.
    pub(crate) fn count_recovery(task: &mut TaskRecord, key: &str) -> Result<(), crate::home::No> {
        if automatic(task, key) && (exhausted(task) || !record_recovery(task, Self::now_secs())) {
            return Err(crate::home::No::new(
                vapor_proto::home::Refusal::Failed,
                STOPPED,
            ));
        }
        Ok(())
    }

    /// No opening will be saved. Count the failed check without spending the checkpoint.
    pub(crate) async fn recovery_program_failed(&self, task: &TaskRecord, key: &str, why: &str) {
        self.change_session(&task.id, |current| {
            if current.session_id == task.session_id
                && automatic(current, key)
                && (!record_recovery(current, Self::now_secs()) || exhausted(current))
            {
                lost::offer_instead(current, why);
            }
        })
        .await;
    }

    /// What the last wrapper of a lost session saved about its client.
    pub(crate) async fn saved_run(&self, task: &TaskRecord) -> Option<Checkpoint> {
        let (files, task) = (Recovery::new(&self.effective_home_dir()), task.clone());
        let read = move || {
            let saved = files.get(&reference(task.session_id.as_ref()?))?;
            eligible(&task, &saved).then_some(saved)
        };
        crate::blocking::run(read).await.ok().flatten()
    }

    /// Nobody may start this run again.
    pub(crate) async fn spend_run(&self, saved: Checkpoint) {
        let files = Recovery::new(&self.effective_home_dir());
        let _ = crate::blocking::run(move || files.consume(&saved)).await;
    }
}

type Saved = std::collections::HashMap<String, Checkpoint>;
type Closed = std::collections::HashSet<String>;

fn reopen(task: &mut TaskRecord, req: Claim, pane: Pane, item: &Checkpoint) {
    let now = DaemonState::now_secs();
    crate::tasks::restore_login(task, item.provider, &item.account, now);
    task.rex_session = pane.session;
    task.rex_window = pane.window;
    task.rex_block = Some(req.block);
    task.session_id = Some(req.session);
    task.pid = Some(req.pid);
    task.attention = None;
    task.state = TaskState::Launching;
    task.headline = crate::tasks::REOPENING.into();
    task.facets.remove(actions::ENDED);
    task.facets.remove(crate::home::finish::FACET);
    // Manual resume looks for an owner under this same lock. A fast claim
    // may precede the first native ID report or the sweep that records it.
    crate::tasks::note_conversation(task, item.provider, &item.account, Some(&item.conversation));
    task.updated_at_secs = now;
}

/// Whether the session has a turn to finish: one was under way, or the client stood at a limit.
/// The limit may still hold. Then the wrapper waits for it, as it does for every other session.
fn interrupted(task: &TaskRecord, run: &Checkpoint, db: &vapor_store::VaporStore) -> bool {
    had_work(task, run) && approvals_enabled(task, db)
}

fn had_work(task: &TaskRecord, run: &Checkpoint) -> bool {
    let lost = |what: &str| {
        task.state == TaskState::Failed
            && task
                .facets
                .get(LOST_FACET)
                .is_some_and(|lost| lost[what] == true)
    };
    let worked = run.working
        && task.attention.is_none()
        && (task.state == TaskState::Working || lost("working"));
    // Nothing works at a limit, so the checkpoint can't say that a turn is open.
    let limited = task
        .attention
        .as_ref()
        .is_some_and(|attention| attention.kind == AttentionKind::Limit);
    worked || (run.options.retries && (limited || lost("limit")))
}

fn approvals_enabled(task: &TaskRecord, db: &vapor_store::VaporStore) -> bool {
    let (Some(host), Some(session)) = (&task.host_id, &task.session_id) else {
        return false;
    };
    // The person's Off can land after the wrapper's last checkpoint.
    // Read the old binding while holding the task write lock.
    db.session_approval(&vapor_proto::session_approval::Subject {
        host_id: host.0.clone(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: session.0.clone(),
    })
    .is_ok_and(|(_, enabled)| enabled)
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    Closed,
    Reopen,
}

/// What to do about a lost session, whose pane was on the server `old`. The person closed a pane
/// that is gone from the same server, unless a signal from elsewhere `killed` its program. A new
/// server gets the first chance to bring its panes back.
fn next(old: Option<&Server>, killed: bool, view: &View, now: u64) -> Next {
    let Some(old) = old.filter(|old| old.host_id == view.server.host_id) else {
        return Next::Wait;
    };
    match (&view.pane, *old == view.server) {
        (None, true) if !killed => Next::Closed,
        (_, true) => Next::Reopen,
        // Since Rex started, because it may have been off for hours.
        (None, false) if view.age(now) >= 5 => Next::Reopen,
        (Some(pane), false) if view.age(now) >= 60 && pane.idle_shell => Next::Reopen,
        _ => Next::Wait,
    }
}

impl DaemonState {
    pub(super) async fn inspect_lost_sessions(
        &self,
        dead: Vec<TaskRecord>,
        check: bool,
    ) -> io::Result<(Vec<TaskRecord>, Closed, Saved)> {
        let state = self.clone();
        crate::blocking::run(move || {
            let files = Recovery::new(&state.effective_home_dir());
            let rex = &state.inner.rex_client;
            let mut closed = Closed::new();
            let mut saved = Saved::new();
            for task in &dead {
                let Some(block) = task.rex_block.as_deref().filter(|b| !b.trim().is_empty()) else {
                    continue;
                };
                // Rex reported this close while the program still ran. A new server can't know it.
                let seen = matches!(
                    actions::ended(task),
                    Some(Ended::Closed | Ended::GroupClosed)
                );
                let item = task
                    .session_id
                    .as_ref()
                    .and_then(|s| files.get(&reference(s)))
                    .filter(|i| eligible(task, i));
                let person_closed = if let Some(item) = &item {
                    let killed = files.signal_that_ended(item).is_some();
                    let says = |view: View| next(item.server.as_ref(), killed, &view, 0);
                    let ask = || rex.recovery_view(block).map(says) == Some(Next::Closed);
                    !killed && (seen || (check && ask()))
                } else {
                    seen || (check && matches!(rex.block_exists(block), Ok(Some(false))))
                };
                if person_closed {
                    closed.insert(block.to_owned());
                }
                if let Some(item) = item {
                    saved.insert(task.id.clone(), item);
                }
            }
            (dead, closed, saved)
        })
        .await
        .map_err(io::Error::other)
    }

    pub(super) async fn discard_closed_recoveries(&self, saved: Saved, closed: Closed) {
        if closed.is_empty() || saved.is_empty() {
            return;
        }
        let state = self.clone();
        let _ = crate::blocking::run(move || {
            let files = Recovery::new(&state.effective_home_dir());
            for (id, item) in saved {
                if closed.contains(&item.block)
                    && state
                        .inner
                        .tasks
                        .read()
                        .ok()
                        .and_then(|t| t.get(&id))
                        .is_some_and(|t| item.matches(&t) && t.state == TaskState::Exited)
                {
                    let _ = files.consume(&item);
                }
            }
        })
        .await;
    }

    pub(super) fn recover_lost_sessions(&self) -> Option<tokio::task::JoinHandle<()>> {
        let item = self.ended_with_rex().try_lock().ok()?;
        let lost = |task: &&TaskRecord| {
            task.host_id.as_ref() == Some(self.host_id())
                && pending(task)
                && !item.as_ref().is_some_and(|item| item.waiting(task))
        };
        let lost = self.with_tasks(|tasks| {
            let lost = tasks.records().filter(lost);
            lost.map(|task| task.id.clone()).collect::<Vec<_>>()
        });
        let lost = lost.filter(|lost| !lost.is_empty())?;
        let state = self.clone();
        Some(crate::spawn_background(async move {
            for id in lost {
                state.recover_lost_session(&id).await;
            }
        }))
    }

    /// Does what [`next`] says for one session.
    async fn recover_lost_session(&self, id: &str) {
        let Some(task) = self.get_task(id).filter(pending) else {
            return;
        };
        let Some(run) = self.saved_run(&task).await else {
            let files = Recovery::new(&self.effective_home_dir());
            let reason = match crate::blocking::run(move || files.settings()).await {
                Ok(None) => "Recovery is off.",
                _ => "Vapor couldn't restore the saved session.",
            };
            self.offer_lost(&task, reason).await;
            return;
        };
        let (state, lost, item) = (self.clone(), task.clone(), run.clone());
        let look = move || {
            let taken = {
                let tasks = state.inner.tasks.read().ok()?;
                tasks.archiving_sessions.contains(&lost.id)
                    || tasks.controlling_panes.contains(&item.block)
                    || tasks
                        .records()
                        .any(|other| competing(other, &item, &lost.id))
            };
            if taken || !item.processes_gone() {
                return None;
            }
            let files = Recovery::new(&state.effective_home_dir());
            let killed = files.signal_that_ended(&item).is_some();
            let view = state.inner.rex_client.recovery_view(&item.block)?;
            let next = next(item.server.as_ref(), killed, &view, Self::now_secs());
            let goes_on = files.settings()?.continue_work
                && interrupted(&lost, &item, &state.vapor_store().ok()?);
            Some((next, goes_on))
        };
        match crate::blocking::run(look).await.ok().flatten() {
            Some((Next::Closed, _)) => self.close_lost(&task, run).await,
            // The next loss, even during the grace period for a new Rex, ends the loop.
            Some(_) if exhausted(&task) => self.offer_lost(&task, STOPPED).await,
            Some((Next::Reopen, goes_on)) => {
                if let Err(no) = crate::home::connections::ordinary(self, &task.cwd).await {
                    self.offer_lost(&task, &no.1).await;
                    return;
                }
                // Each run has one key, written down before Rex hears of it. So the daemon can
                // stop at any point, and Rex still opens one pane.
                let key = reference(&run.session);
                let prompt = goes_on.then(|| CONTINUE_PROMPT.to_owned());
                if let Err(no) = actions::reopen(self, id, &key, prompt).await {
                    if lost::folder(self, &task.cwd).is_err() {
                        self.ended_with_rex()
                            .lock()
                            .await
                            .get_or_insert_default()
                            .wait(run.session, no.1);
                    } else {
                        eprintln!(
                            "vapord: session {id} is lost, and didn't open again: {}",
                            no.1
                        );
                    }
                }
            }
            _ => {}
        }
    }

    async fn offer_lost(&self, task: &TaskRecord, reason: &str) {
        let _turn = self.session_turn().lock().await;
        self.change_session(&task.id, |current| {
            if current.session_id == task.session_id && pending(current) {
                lost::offer_instead(current, reason);
            }
        })
        .await;
    }

    /// Rex couldn't say so at first, but the person had closed the pane.
    async fn close_lost(&self, task: &TaskRecord, item: Checkpoint) {
        let _turn = self.session_turn().lock().await;
        self.spend_run(item).await;
        let closed = self.inner.tasks.write().ok().and_then(|mut tasks| {
            let same = tasks.get(&task.id).as_ref() == Some(task);
            same.then(|| tasks.close(&task.id, super::CLOSED_IN_REX, Self::now_secs()))?
        });
        if let Some(closed) = closed {
            self.publish_if_present(closed);
            let _ = self.persist_tasks().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::actions::{ENDED, ended, tests::opens};
    use crate::rex_client::RexClient;
    use crate::rex_link::tests::{FakeRex, STARTED, groups, until, willing};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use vapor_proto::home::Rex;
    use vapor_proto::{RESUME_FACET, SessionId};

    fn server(host: &str, instance: &str) -> Server {
        Server {
            host_id: host.into(),
            instance_id: instance.into(),
        }
    }

    fn working() -> TaskRecord {
        serde_json::from_value(json!({
            "id":"original","host_id":"local","session_id":"before","provider":"claude",
            "account_id":"claude:a","cwd":"/","project":"project","title":"work","rex_session":"s-1",
            "prompt":"","headline":"","created_at_secs":2,"updated_at_secs":10,"state":"working"
        })).unwrap()
    }

    /// What the wrapper of `working` had saved.
    fn checkpoint(generation: &str, host: &str) -> Checkpoint {
        serde_json::from_value(json!({
            "generation": generation, "host": host,
            "session": "before", "block": "b-2", "server": server("local", "first"),
            "wrapper": i32::MAX, "wrapper_birth": "1", "child": i32::MAX, "child_birth": "1",
            "saved": 1, "cwd": "/", "cwd_key": "", "account": "claude:a", "provider": "claude",
            "profile_key": "", "conversation": "11111111-2222-4333-8444-555555555555",
            "relative_file": "", "working": true, "options": {
                "mode": "plan", "permissions": "off", "native_review": false,
                "launch_questions": false, "retries": true, "followup": true, "primer": true,
            },
        }))
        .unwrap()
    }

    fn attention(kind: AttentionKind) -> Option<vapor_proto::TaskAttention> {
        Some(vapor_proto::TaskAttention {
            kind,
            message: "No login has room.".into(),
            since_secs: 5,
        })
    }

    #[test]
    fn an_off_decision_after_the_last_working_checkpoint_vetoes_continuation() {
        use vapor_proto::session_approval::Subject;
        let db = vapor_store::VaporStore::open_in_memory("local").unwrap();
        let run = checkpoint("", "local");
        let mut task = working();
        let subject = Subject {
            host_id: "local".into(),
            task_id: task.id.clone(),
            created_at_secs: task.created_at_secs,
            session_id: "before".into(),
        };
        assert!(interrupted(&task, &run, &db));
        assert_eq!(
            db.change_session_approval(&subject, 1, false).unwrap(),
            Some((2, false))
        );
        assert!(!interrupted(&task, &run, &db));
        task.state = TaskState::Failed;
        task.facets
            .insert(LOST_FACET.to_owned(), json!({"working":true}));
        assert!(!interrupted(&task, &run, &db));
        assert_eq!(
            db.change_session_approval(&subject, 2, true).unwrap(),
            Some((3, true))
        );
        assert!(interrupted(&task, &run, &db));
    }

    // [limit.wait] Nothing works at a limit, so the checkpoint alone can't say that a turn is open.
    #[test]
    fn a_session_at_its_limit_has_a_turn_to_finish() {
        let db = vapor_store::VaporStore::open_in_memory("local").unwrap();
        let mut run = checkpoint("", "local");
        run.working = false;
        let mut quiet = run.clone();
        quiet.options.retries = false;
        let mut waits = working();
        waits.state = TaskState::Waiting;
        waits.attention = attention(AttentionKind::Limit);
        let mut lost = working();
        lost.state = TaskState::Failed;
        lost.facets
            .insert(LOST_FACET.to_owned(), json!({"waiting":true, "limit":true}));
        for task in [&waits, &lost] {
            assert!(interrupted(task, &run, &db));
            assert!(!interrupted(task, &quiet, &db), "nothing types into it");
        }
        // It asked the person something, or it had nothing to do.
        waits.attention = attention(AttentionKind::Permission);
        assert!(!interrupted(&waits, &run, &db));
        waits.attention = None;
        assert!(!interrupted(&waits, &run, &db));
    }

    #[test]
    fn a_quick_claim_owns_the_conversation_before_the_first_child_starts() {
        let id = "11111111-2222-4333-8444-555555555555";
        let mut task = working();
        let req = Claim {
            reference: "ref".into(),
            session: SessionId("after".into()),
            block: "new".into(),
            pid: 42,
            digest: String::new(),
        };
        let pane = view(&server("local", "new"), Some(false)).pane.unwrap();
        reopen(&mut task, req, pane, &checkpoint("", "local"));
        assert_eq!(task.state, TaskState::Launching);
        assert!(super::super::runs_conversation(&task, id));
    }

    /// What the `rex` program says about a pane, or that there is none.
    fn seen(current: &Server, idle_shell: Option<bool>) -> Value {
        json!({
            "server":current, "started":"1970-01-01T00:01:40.001Z",
            "missing":idle_shell.is_none(),
            "pane":idle_shell.map(|idle| json!({"session":"project", "idle_shell":idle})),
        })
    }

    fn view(current: &Server, idle_shell: Option<bool>) -> View {
        serde_json::from_value(seen(current, idle_shell)).unwrap()
    }

    #[test]
    fn only_a_pane_that_the_person_closed_stays_closed() {
        let here = server("local", "first");
        let next = |killed, pane| next(Some(&here), killed, &view(&here, pane), 100);
        assert_eq!(next(false, None), Next::Closed);
        assert_eq!(next(true, None), Next::Reopen);
        for idle in [false, true] {
            assert_eq!(next(false, Some(idle)), Next::Reopen);
        }
    }

    #[test]
    fn a_new_server_gets_time_to_restore_even_after_a_long_outage() {
        let old = server("local", "first");
        let new = server("local", "second");
        let decide = |pane, now| next(Some(&old), false, &view(&new, pane), now);
        assert_eq!(decide(None, 104), Next::Wait);
        assert_eq!(decide(None, 105), Next::Reopen);
        assert_eq!(decide(Some(true), 159), Next::Wait);
        assert_eq!(decide(Some(true), 160), Next::Reopen);
        assert_eq!(decide(Some(false), 300), Next::Wait);
        let elsewhere = view(&server("other", "second"), None);
        for (old, view) in [(None, view(&new, None)), (Some(&old), elsewhere)] {
            assert_eq!(next(old, false, &view, 300), Next::Wait);
        }
    }

    /// A `rex` program that says this about the pane of the lost session.
    struct Says(Value);

    impl RexClient for Says {
        fn recovery_view(&self, block: &str) -> Option<View> {
            assert_eq!(block, "b-2");
            serde_json::from_value(self.0.clone()).ok()
        }
    }

    /// The program of the session `original`, in the pane `b-2`, ended without a word. Returns
    /// what its wrapper had saved.
    fn lose(state: &DaemonState) -> Checkpoint {
        let files = Recovery::new(&state.effective_home_dir());
        files.configure(Some(true)).unwrap();
        let run = checkpoint(&files.settings().unwrap().generation, &state.host_id().0);
        files.save(&run).unwrap();
        let mut task = working();
        task.host_id = Some(run.host.clone());
        task.pid = Some(run.wrapper);
        task.rex_block = Some(run.block.clone());
        state.hold_tasks().upsert(task);
        run
    }

    // [sessions.reopen] Rex can claim the pane before or after the reaper.
    // A replacement's limit cannot start a turn on the previous login.
    #[tokio::test]
    async fn rex_recovers_the_saved_login_if_the_replacement_never_saved_a_turn() {
        use vapor_proto::{
            AccountId,
            ProviderKind::{Antigravity, Claude, Codex},
        };
        for (from, to) in [
            (Claude, Claude),
            (Claude, Codex),
            (Codex, Antigravity),
            (Antigravity, Claude),
        ] {
            for reap in [false, true] {
                let fake = FakeRex::new();
                let pid = std::process::id();
                let mut pane = seen(&server("local", "second"), Some(false));
                pane["pane"]["foreground"] = pid.into();
                let state = fake.daemon().with_rex_client(Arc::new(Says(pane)));
                let mut run = lose(&state);
                run.provider = from;
                run.account = AccountId(format!("{}:a", from.as_str()));
                run.working = false;
                run.options.turn_off_approvals();
                let files = Recovery::new(&state.effective_home_dir());
                files.save(&run).unwrap();
                let mut task = state.get_task("original").unwrap();
                crate::tasks::note_conversation(
                    &mut task,
                    from,
                    &run.account,
                    Some(&run.conversation),
                );
                task.provider = to;
                task.account_id = Some(AccountId(format!("{}:b", to.as_str())));
                task.state = TaskState::Waiting;
                task.attention = attention(AttentionKind::Limit);
                state.hold_tasks().upsert(task);
                if reap {
                    assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
                    let lost = state.get_task("original").unwrap();
                    assert!(pending(&lost), "{from:?} to {to:?}");
                    assert_eq!(state.saved_run(&lost).await.as_ref(), Some(&run));
                    assert_eq!(lost.conversation_provider(), Some(from));
                    assert_eq!(lost.conversation_account().as_ref(), Some(&run.account));
                }
                let claim = || Claim {
                    reference: reference(&run.session),
                    session: SessionId("restored".into()),
                    block: run.block.clone(),
                    pid,
                    digest: run.digest(),
                };
                assert!(!state.claim_rex_restore(claim()).await.unwrap());
                let task = state.get_task("original").unwrap();
                assert_eq!(task.provider, from);
                assert_eq!(task.account_id.as_ref(), Some(&run.account));
                assert_eq!(task.conversation_provider(), Some(from));
                assert_eq!(task.conversation_account(), task.account_id);
                assert_eq!(
                    task.facets[vapor_proto::NATIVE_SESSION_FACET]["id"],
                    run.conversation
                );
                assert!(state.claim_rex_restore(claim()).await.is_err());
            }
        }
    }

    // [sessions.reopen] The new wrapper may end before writing its own checkpoint.
    #[tokio::test]
    async fn the_first_checkpoint_respects_off_even_if_the_old_terminal_is_gone() {
        for retained in [false, true] {
            let fake = FakeRex::new();
            // This process lives only until the daemon has accepted the restore.
            // Closing its stdin ends it before a wrapper can save a second record.
            let mut wrapper = std::process::Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pid = wrapper.id();
            let mut pane = seen(&server("local", "second"), Some(false));
            pane["pane"]["foreground"] = pid.into();
            let state = fake.daemon().with_rex_client(Arc::new(Says(pane)));
            let files = Recovery::new(&state.effective_home_dir());
            files.configure(Some(true)).unwrap();
            let mut run = checkpoint(&files.settings().unwrap().generation, &state.host_id().0);
            run.earlier_terminal = Some("session-original".into());
            run.options.permissions = "fixed-auto".into();
            run.options.native_review = true;
            run.options.launch_questions = true;
            files.save(&run).unwrap();
            if retained {
                let mut task = working();
                task.host_id = Some(run.host.clone());
                task.pid = Some(run.wrapper);
                task.rex_block = Some(run.block.clone());
                let subject = vapor_proto::session_approval::Subject {
                    host_id: run.host.0.clone(),
                    task_id: task.id.clone(),
                    created_at_secs: task.created_at_secs,
                    session_id: run.session.0.clone(),
                };
                let db = state.vapor_store().unwrap();
                assert_eq!(
                    db.change_session_approval(&subject, 1, false).unwrap(),
                    Some((2, false))
                );
                state.hold_tasks().upsert(task);
            }
            let session = SessionId("after".into());
            let claim = Claim {
                reference: reference(&run.session),
                session: session.clone(),
                block: run.block.clone(),
                pid,
                digest: run.digest(),
            };
            assert!(!state.claim_rex_restore(claim).await.unwrap());
            assert!(wrapper.wait().unwrap().success());
            state.reload_tasks();
            let saved = files.get(&reference(&session)).unwrap();
            assert!(!saved.working);
            assert_eq!(saved.conversation, run.conversation);
            let opts = &saved.options;
            assert_eq!(opts.permissions, "off", "retained={retained}");
            assert!(
                !opts.native_review && !opts.launch_questions && !opts.retries && !opts.followup
            );
            assert!(opts.primer);
            assert_eq!(opts.mode, run.options.mode);

            let pid = std::process::id();
            let mut pane = seen(&server("local", "third"), Some(false));
            pane["pane"]["foreground"] = pid.into();
            let restarted = state.with_rex_client(Arc::new(Says(pane)));
            let next = SessionId("after-again".into());
            let retry = || Claim {
                reference: reference(&session),
                session: next.clone(),
                block: saved.block.clone(),
                pid,
                digest: saved.digest(),
            };
            assert!(!restarted.claim_rex_restore(retry()).await.unwrap());
            assert!(restarted.claim_rex_restore(retry()).await.is_err());
            let restored = files.get(&reference(&next)).unwrap();
            assert_eq!(restored.conversation, run.conversation);
            assert_eq!(restored.options.permissions, "off");
            assert!(!restored.working);
        }
    }

    // [sessions.reopen] The old service kept a lost Claude terminal with only a timestamp.
    #[tokio::test]
    async fn a_retained_terminal_after_an_upgrade_reopens_once_without_a_prompt() {
        let fake = FakeRex::new();
        let pid = std::process::id();
        let mut pane = seen(&server("local", "second"), Some(false));
        pane["pane"]["foreground"] = pid.into();
        let state = fake.daemon().with_rex_client(Arc::new(Says(pane)));
        let files = Recovery::new(&state.effective_home_dir());
        files.configure(Some(true)).unwrap();
        let mut run = checkpoint(&files.settings().unwrap().generation, &state.host_id().0);
        let mut task = working();
        task.origin = vapor_proto::TaskOrigin::Terminal;
        task.id = "session-original".into();
        task.host_id = Some(run.host.clone());
        task.pid = Some(run.wrapper);
        task.rex_block = Some(run.block.clone());
        crate::tasks::note_conversation(
            &mut task,
            run.provider,
            &run.account,
            Some(&run.conversation),
        );
        task.state = TaskState::Failed;
        let claim = |run: &Checkpoint| Claim {
            reference: reference(&run.session),
            session: SessionId("after".into()),
            block: run.block.clone(),
            pid,
            digest: run.digest(),
        };
        for (earlier, lost) in [
            (None, json!({"at":10})),
            (Some("session-other"), json!({"at":10})),
            (Some("session-original"), json!({"at":"invalid"})),
            (
                Some("session-original"),
                json!({"at":10,"rex_recovery":false}),
            ),
            (
                Some("session-original"),
                json!({"at":10,"reason":"Stopped"}),
            ),
            (Some("session-original"), json!({"at":10,"working":true})),
        ] {
            run.earlier_terminal = earlier.map(str::to_owned);
            files.save(&run).unwrap();
            task.facets.insert(LOST_FACET.into(), lost);
            state.hold_tasks().upsert(task.clone());
            assert!(state.claim_rex_restore(claim(&run)).await.is_err());
        }
        run.earlier_terminal = Some(task.id.clone());
        files.save(&run).unwrap();
        task.facets.insert(LOST_FACET.into(), json!({"at":10}));
        // The earlier service cleared attention. A stray limit could otherwise
        // let a retry run a turn after the upgrade.
        task.attention = attention(AttentionKind::Limit);
        state.hold_tasks().upsert(task.clone());
        assert!(state.claim_rex_restore(claim(&run)).await.is_err());
        task.attention = None;
        let mut same = seen(&server("local", "first"), Some(false));
        same["pane"]["foreground"] = pid.into();
        let before = state.clone().with_rex_client(Arc::new(Says(same)));
        state.hold_tasks().upsert(task.clone());
        assert!(before.claim_rex_restore(claim(&run)).await.is_err());
        assert!(!state.claim_rex_restore(claim(&run)).await.unwrap());
        assert!(state.claim_rex_restore(claim(&run)).await.is_err());
        let restored = state.get_task(&task.id).unwrap();
        assert_eq!(restored.session_id, Some(SessionId("after".into())));
        assert_eq!(restored.state, TaskState::Launching);
        assert!(!restored.facets.contains_key(LOST_FACET));
    }

    // [sessions.reopen] Count attempts in a rolling window, even after a clock rollback.
    #[test]
    fn recovery_counts_the_last_ten_minutes_of_one_session() {
        let mut task = working();
        for now in [100, 200, 300] {
            assert!(record_recovery(&mut task, now));
        }
        assert!(!record_recovery(&mut task, 99));
        assert!(!record_recovery(&mut task, 699));
        assert!(record_recovery(&mut task, 700));
        assert!(!record_recovery(&mut task, 701));
        assert!(record_recovery(&mut working(), 701));
    }

    // [sessions.reopen] Each new wrapper saves its checkpoint and immediately disappears.
    #[tokio::test]
    async fn three_short_lived_wrappers_leave_the_next_opening_to_the_person() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let mut run = lose(&state);
        let files = Recovery::new(&state.effective_home_dir());
        let rex = fake.serve(groups(), |ask| {
            let mut reply = willing(ask)?;
            if ask["run"] == "open" {
                reply["done"]["block"] = json!("b-2");
            } else if ask["run"] == "look" {
                reply["done"]["ended"] = json!(true);
            }
            Some(reply)
        });
        until(&state, Rex::Connected).await;
        for n in 1..=3 {
            assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
            state.recover_lost_sessions().unwrap().await.unwrap();
            assert_eq!(opens(&rex.lock().unwrap()).len(), n);
            // Reload only what the daemon saved before the wrapper started.
            state.reload_tasks();
            run.session = SessionId(format!("wrapper-{n}"));
            let request = vapor_proto::AttachTaskRequest {
                session_id: run.session.clone(),
                pid: run.wrapper,
                host_id: Some(run.host.clone()),
                account_id: run.account.clone(),
                native_session_id: Some(run.conversation.clone()),
                rex_block: Some(run.block.clone()),
            };
            state
                .hold_tasks()
                .attach("original", &request, Some(state.host_id()), None, 100)
                .unwrap();
            files.save(&run).unwrap();
        }
        // A restore in the original pane can race the sweep for dead wrappers.
        let mut pane = seen(&server("local", "second"), Some(false));
        let pid = std::process::id();
        pane["pane"]["foreground"] = pid.into();
        let restored = state.clone().with_rex_client(Arc::new(Says(pane)));
        let claim = || Claim {
            reference: reference(&run.session),
            session: SessionId("fourth".into()),
            block: run.block.clone(),
            pid,
            digest: run.digest(),
        };
        let refusal = restored.claim_rex_restore(claim()).await.unwrap_err();
        assert_eq!(refusal.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(refusal.to_string(), STOPPED);
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        state.reload_tasks();
        assert!(state.recover_lost_sessions().is_none());
        let refusal = restored.claim_rex_restore(claim()).await.unwrap_err();
        assert_eq!(refusal.to_string(), STOPPED);
        assert_eq!(opens(&rex.lock().unwrap()).len(), 3);
        lost::look(&state).await;
        let needs = crate::home::needs::read(&state);
        assert_eq!(needs.len(), 1);
        assert!(needs[0].text.contains("three times in ten minutes"));
        assert!(
            state
                .saved_run(&state.get_task("original").unwrap())
                .await
                .is_some()
        );
        actions::reopen(&state, "original", &reference(&run.session), None)
            .await
            .unwrap();
        assert_eq!(opens(&rex.lock().unwrap()).len(), 4);
        lost::look(&state).await;
        assert!(crate::home::needs::read(&state).is_empty());
    }

    #[tokio::test]
    async fn a_lost_session_opens_once_with_the_options_that_it_had() {
        let data = tempfile::tempdir().unwrap();
        let daemon = |fake: &FakeRex| {
            let pool = Some(data.path().join("pool.json"));
            fake.give(DaemonState::load_or_new(Default::default(), pool, None).unwrap())
        };
        let fake = FakeRex::new();
        let linked = daemon(&fake);
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let run = lose(&state);
        let files = Recovery::new(&state.effective_home_dir());
        // The daemon ends before Rex answers.
        let _rex = fake.serve(groups(), |ask| {
            (ask["run"] == "group").then(|| willing(ask).unwrap())
        });
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        assert_eq!(state.get_task("original").unwrap().rex_block, None);
        assert_eq!(files.get(&reference(&run.session)), None);
        drop((state, linked));

        let fake = FakeRex::new();
        let state = daemon(&fake);
        let mut events = state.subscribe();
        let rex = fake.serve(groups(), willing);
        let task = || state.get_task("original").unwrap();
        while task().rex_block.is_none() {
            events.recv().await.unwrap();
        }
        let asked = rex.lock().unwrap().clone();
        let [open] = opens(&asked)[..] else {
            panic!("{asked:?}")
        };
        assert_eq!(open["key"], reference(&run.session));
        let resume = json!({
            "id": run.conversation, "account_id": run.account, "options": run.options,
            "prompt": CONTINUE_PROMPT,
        });
        assert_eq!(task().facets[RESUME_FACET], resume);

        // Its next client ended before it saved a record.
        let mut lost = task();
        lost.session_id = Some(SessionId("next".into()));
        lost.state = TaskState::Failed;
        lost.facets.insert(LOST_FACET.into(), json!({}));
        state.hold_tasks().upsert(lost);
        actions::reopen(&state, "original", "again", None)
            .await
            .unwrap();
        assert_eq!(task().facets[RESUME_FACET]["options"], json!(run.options));
    }

    #[tokio::test]
    async fn a_session_that_a_signal_ended_comes_back_and_a_closed_one_doesnt() {
        for (instance, signal) in [
            ("first", None),
            ("first", Some(15)),
            // The one that the person closed waited for its end while Rex restarted.
            ("second", None),
            ("second", Some(15)),
        ] {
            let fake = FakeRex::new();
            let linked = fake.daemon();
            let gone = seen(&server("local", instance), None);
            let state = linked.clone().with_rex_client(Arc::new(Says(gone)));
            let run = lose(&state);
            let files = Recovery::new(&state.effective_home_dir());
            if let Some(signal) = signal {
                let marked = files.ended_by_signal(&run.session, run.wrapper, signal);
                marked.unwrap();
            }
            let mut task = state.get_task("original").unwrap();
            task.facets.insert(ENDED.into(), json!(Ended::Closed));
            state.hold_tasks().upsert(task);
            // A pane that Rex shows again wasn't closed after all.
            let rex = fake.serve(json!([]), willing);
            until(&state, Rex::Connected).await;
            state.reap_dead_tasks().await.unwrap();
            if let Some(job) = state.recover_lost_sessions() {
                job.await.unwrap();
            }
            let task = state.get_task("original").unwrap();
            let closed = signal.is_none().then_some(Ended::Closed);
            assert_eq!(ended(&task), closed, "{instance}, {signal:?}");
            let opened = opens(&rex.lock().unwrap()).len();
            assert_eq!(opened, usize::from(signal.is_some()));
            assert_eq!(files.get(&reference(&run.session)), None);
        }
    }

    // [sessions.reopen] A restore in the existing pane and a new pane share one count.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restored_session_comes_back_once_more_when_its_wrapper_ends_early() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let mut wrapper = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let mut pane = seen(&server("local", "second"), Some(false));
        pane["pane"]["foreground"] = wrapper.id().into();
        let state = linked.clone().with_rex_client(Arc::new(Says(pane)));
        let run = lose(&state);
        let claim = |session: &str| Claim {
            reference: reference(&run.session),
            session: SessionId(session.into()),
            block: run.block.clone(),
            pid: wrapper.id(),
            digest: run.digest(),
        };
        // [sessions.reopen] A policy refusal leaves the checkpoint untouched.
        state.connections_only_for_test(true);
        assert_eq!(
            state
                .claim_rex_restore(claim("blocked"))
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        state.connections_only_for_test(false);
        // The turn that was under way goes on, and only one wrapper gets it.
        assert!(state.claim_rex_restore(claim("after")).await.unwrap());
        assert!(state.claim_rex_restore(claim("late")).await.is_err());
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 0);

        wrapper.kill().unwrap();
        wrapper.wait().unwrap();
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        // The turn may have gone on already, so nobody asks for it again.
        let resume = json!({
            "id": run.conversation, "account_id": run.account, "options": run.options,
        });
        let task = state.get_task("original").unwrap();
        assert_eq!(task.facets[RECOVERIES].as_array().unwrap().len(), 2);
        assert_eq!(task.facets[RESUME_FACET], resume);
    }

    // [limit.wait] A session at its limit has a turn to finish as soon as there is room. Rex or
    // the whole Mac can restart while it waits.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_that_waited_at_its_limit_goes_on_after_a_restart() {
        // The wrapper saves that nothing works, because the client stands at its limit.
        let wait = |state: &DaemonState| {
            let mut run = lose(state);
            run.working = false;
            let files = Recovery::new(&state.effective_home_dir());
            files.save(&run).unwrap();
            let mut task = state.get_task("original").unwrap();
            task.state = TaskState::Waiting;
            task.attention = attention(AttentionKind::Limit);
            state.hold_tasks().upsert(task);
            run
        };

        // Vapor opens the pane again.
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        wait(&state);
        let _rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        let resume = state.get_task("original").unwrap().facets[RESUME_FACET].clone();

        // Rex brings the pane back by itself.
        let mut wrapper = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let mut pane = seen(&server("local", "second"), Some(false));
        pane["pane"]["foreground"] = wrapper.id().into();
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let state = linked.clone().with_rex_client(Arc::new(Says(pane)));
        let run = wait(&state);
        let claim = Claim {
            reference: reference(&run.session),
            session: SessionId("after".into()),
            block: run.block.clone(),
            pid: wrapper.id(),
            digest: run.digest(),
        };
        let restored = state.claim_rex_restore(claim).await;
        wrapper.kill().unwrap();
        wrapper.wait().unwrap();
        assert_eq!(
            (resume["prompt"] == CONTINUE_PROMPT, restored.unwrap()),
            (true, true),
            "goes on when Vapor opens it, and when Rex restores it"
        );
    }

    // [sessions.reopen] Removing a restriction must never replay a prompt.
    #[tokio::test]
    async fn a_policy_change_keeps_the_checkpoint_for_a_manual_open() {
        let fake = FakeRex::new();
        let shell = seen(&server("local", "first"), Some(true));
        // FakeRex holds a weak reference to the original daemon while
        // with_rex_client supplies the pane readings through a separate handle.
        let linked = fake.daemon();
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let run = lose(&state);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.connections_only_for_test(true);
        state.recover_lost_sessions().unwrap().await.unwrap();
        state.reload_tasks();
        state.connections_only_for_test(false);
        assert!(state.recover_lost_sessions().is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        let task = state.get_task("original").unwrap();
        assert_eq!(task.session_id.as_ref(), Some(&run.session));
        actions::reopen(&state, "original", &reference(&run.session), None)
            .await
            .unwrap();
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        let task = state.get_task("original").unwrap();
        assert_eq!(task.facets[RESUME_FACET]["options"], json!(run.options));
        assert!(task.facets[RESUME_FACET].get("prompt").is_none());
    }

    // [sessions.reopen] Recovery hands a refused session back to the person.
    #[tokio::test]
    async fn a_lost_session_that_rex_refuses_to_open_is_not_forgotten() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let run = lose(&state);
        let mut tries = 0;
        let rex = fake.serve(groups(), move |ask| {
            tries += usize::from(ask["run"] == "open");
            if ask["run"] == "open" && tries == 1 {
                // The group has as many tabs as Rex takes.
                return Some(json!({"no": "too many windows code=conflict status=409"}));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        state.reload_tasks();
        assert!(state.recover_lost_sessions().is_none());
        lost::look(&state).await;
        let task = state.get_task("original").unwrap();
        assert!(task.facets[LOST_FACET].get("rex_recovery").is_none());
        assert_eq!(task.session_id.as_ref(), Some(&run.session));
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        let needs = crate::home::needs::read(&state);
        assert_eq!(needs.len(), 1);
        assert!(needs[0].text.starts_with("1 session ended with Rex.\n"));
        actions::reopen(&state, "original", &reference(&run.session), None)
            .await
            .unwrap();
        assert_eq!(opens(&rex.lock().unwrap()).len(), 2);
        let task = state.get_task("original").unwrap();
        assert_eq!(task.facets[RESUME_FACET]["options"], json!(run.options));
        assert!(task.facets[RESUME_FACET].get("prompt").is_none());
    }

    // [sessions.reopen] Keep the checkpoint until the person can restore the folder.
    #[tokio::test]
    async fn a_missing_folder_leaves_recovery_to_the_item() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let mut run = lose(&state);
        let home = state.effective_home_dir();
        let folder = home.join("code/shop-fix");
        run.cwd = folder.to_string_lossy().into_owned();
        Recovery::new(&home).save(&run).unwrap();
        let mut task = state.get_task("original").unwrap();
        task.cwd.clone_from(&run.cwd);
        state.hold_tasks().upsert(task);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        let before = state.get_task("original").unwrap();
        state.recover_lost_sessions().unwrap().await.unwrap();
        lost::look(&state).await;
        let needs = crate::home::needs::read(&state);
        assert_eq!(needs.len(), 1);
        assert_eq!(
            needs[0].text,
            "1 session ended with Rex.\nThere is no folder ~/code/shop-fix.\nRex interrupted work in 1 session."
        );
        assert_eq!(state.get_task("original").unwrap(), before);
        assert_eq!(state.saved_run(&before).await.as_ref(), Some(&run));
        std::fs::create_dir_all(folder).unwrap();
        assert!(state.recover_lost_sessions().is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        let answer = vapor_proto::home::Given::One("approve".into());
        crate::home::needs::answer(&state, needs[0].id.clone(), needs[0].seen.clone(), answer)
            .await
            .unwrap();
        let mut events = state.subscribe();
        while state.get_task("original").unwrap().rex_block.as_deref() != Some("b-new") {
            events.recv().await.unwrap();
        }
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
        let opened = state.get_task("original").unwrap();
        assert!(!opened.facets.contains_key(RECOVERIES));
    }

    // [sessions.reopen] The recovery's own pane opened, and then no wrapper registered.
    #[tokio::test]
    async fn a_recovered_session_that_never_starts_is_not_forgotten() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        lose(&state);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        let mut wake = state.home_signal().subscribe();
        state.recover_lost_sessions().unwrap().await.unwrap();
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);

        // Nobody waits two real minutes for a wrapper here.
        tokio::time::pause();
        while ended(&state.get_task("original").unwrap()).is_none() {
            wake.changed().await.unwrap();
        }
        tokio::time::resume();
        assert!(state.recover_lost_sessions().is_none());
        lost::look(&state).await;
        let needs = crate::home::needs::read(&state);
        assert_eq!(needs.len(), 1);
        assert!(needs[0].text.contains("It never started."));
    }

    // [sessions.reopen] The person turns the recovery off while a session waits for it.
    #[tokio::test]
    async fn a_session_that_waits_for_the_recovery_is_offered_once_that_is_off() {
        check_recovery_offer(false, "Recovery is off.").await;
    }

    #[tokio::test]
    async fn a_missing_checkpoint_does_not_mean_recovery_is_off() {
        check_recovery_offer(true, "Vapor couldn't restore the saved session.").await;
    }

    async fn check_recovery_offer(enabled: bool, reason: &str) {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        // Rex has a minute to bring the pane back by itself.
        let shell = seen(&server("local", "second"), Some(false));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let mut run = lose(&state);
        let files = Recovery::new(&state.effective_home_dir());
        run.session = SessionId::new(run.wrapper, STARTED - 30);
        files.save(&run).unwrap();
        let mut task = state.get_task("original").unwrap();
        task.session_id = Some(run.session.clone());
        state.hold_tasks().upsert(task);
        let _rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        state.recover_lost_sessions().unwrap().await.unwrap();
        lost::look(&state).await;
        assert!(crate::home::needs::read(&state).is_empty());

        if enabled {
            files.consume(&run).unwrap();
        } else {
            files.configure(None).unwrap();
        }
        if let Some(job) = state.recover_lost_sessions() {
            job.await.unwrap();
        }
        lost::look(&state).await;
        let needs = crate::home::needs::read(&state);
        assert_eq!(needs.len(), 1, "it stays closed, and nobody hears of it");
        assert!(needs[0].text.starts_with("1 session ended with Rex"));
        assert!(needs[0].text.contains(reason));
        assert!(state.recover_lost_sessions().is_none());
    }

    // [sessions.reopen] An update can briefly leave the daemon without a working wrapper.
    #[tokio::test]
    async fn three_failed_wrapper_checks_leave_the_session_to_the_person() {
        let fake = FakeRex::new();
        let linked = fake.daemon();
        let shell = seen(&server("local", "first"), Some(true));
        let state = linked.clone().with_rex_client(Arc::new(Says(shell)));
        let run = lose(&state);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        std::fs::remove_file(state.effective_home_dir().join("vapor")).unwrap();
        for attempt in 1..=3 {
            state.recover_lost_sessions().unwrap().await.unwrap();
            state.reload_tasks();
            lost::look(&state).await;
            let needs = crate::home::needs::read(&state);
            if attempt < 3 {
                assert!(needs.is_empty());
            } else {
                assert_eq!(needs.len(), 1);
                assert!(needs[0].text.contains("vapor update"));
            }
        }
        assert!(state.recover_lost_sessions().is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        let task = state.get_task("original").unwrap();
        assert_eq!(state.saved_run(&task).await, Some(run));
    }

    // [sessions.reopen] A pane the person closed is not restored by a racing Rex restart,
    // while a signal-killed session clears any stale ended facet when it reopens.
    #[tokio::test]
    async fn claim_rex_restore_refuses_manual_close_and_clears_ended_after_signal() {
        let pid = std::process::id();
        for closed in [Ended::Closed, Ended::GroupClosed] {
            let fake = FakeRex::new();
            let mut pane = seen(&server("local", "second"), Some(false));
            pane["pane"]["foreground"] = pid.into();
            let state = fake.daemon().with_rex_client(Arc::new(Says(pane)));
            let run = lose(&state);
            let mut task = state.get_task("original").unwrap();
            task.facets.insert(ENDED.into(), json!(closed));
            state.hold_tasks().upsert(task);
            let claim = Claim {
                reference: reference(&run.session),
                session: SessionId("after-close".into()),
                block: run.block.clone(),
                pid,
                digest: run.digest(),
            };
            assert!(
                state.claim_rex_restore(claim).await.is_err(),
                "manual {closed:?} must not resurrect via claim_rex_restore"
            );
        }

        // With a signal mark beside the checkpoint, the person did not close it;
        // reopening must clear the stale ended facet so the restored task is live.
        let fake = FakeRex::new();
        let mut pane = seen(&server("local", "second"), Some(false));
        pane["pane"]["foreground"] = pid.into();
        let state = fake.daemon().with_rex_client(Arc::new(Says(pane)));
        let run = lose(&state);
        let files = Recovery::new(&state.effective_home_dir());
        files
            .ended_by_signal(&run.session, run.wrapper, 15)
            .unwrap();
        let mut task = state.get_task("original").unwrap();
        task.facets.insert(ENDED.into(), json!(Ended::Closed));
        state.hold_tasks().upsert(task);
        let claim = Claim {
            reference: reference(&run.session),
            session: SessionId("after-signal".into()),
            block: run.block.clone(),
            pid,
            digest: run.digest(),
        };
        assert!(state.claim_rex_restore(claim).await.is_ok());
        let restored = state.get_task("original").unwrap();
        assert_eq!(restored.state, TaskState::Launching);
        assert_eq!(ended(&restored), None);
        assert_eq!(
            crate::home::sessions::state_of(&restored),
            vapor_proto::home::SessionState::Working
        );
    }
}
