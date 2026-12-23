// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Restore a local session in place. The session record keeps its history
//! and marks. The new wrapper gets a fresh inbox and approval instance.

use super::DaemonState;
use std::io;
use vapor_core::{RoutePlacement, RoutePlan};
use vapor_proto::{AdoptSessionRequest, LOST_FACET, TaskRecord, TaskState};
pub(super) use vapor_providers::rex_recovery::eligible;
use vapor_providers::rex_recovery::{
    Checkpoint, Claim, Pane, Recovery, Replacement, View, competing, reference,
};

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
        let (original, task, allowed) = crate::blocking::run(move || {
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
            let (pane, after_upgrade) = state.confirm_rex_pane(&item, &req).ok_or_else(conflict)?;
            let db = state.vapor_store()?;
            let mut tasks = state.inner.tasks.write().map_err(|_| conflict())?;
            let id = tasks
                .id_for_session(&item.session.0)
                .or_else(|| item.earlier_terminal.clone())
                .ok_or_else(conflict)?;
            let prior = tasks.get(&id);
            let fresh_id = format!("session-{}", req.session.0);
            if !prior.as_ref().map_or(after_upgrade, |t| eligible(t, &item))
                || tasks.archiving_sessions.contains(&id)
                || tasks.controlling_panes.contains(&item.block)
                || req.session == item.session
                || tasks.id_for_session(&req.session.0).is_some()
                || tasks.get(&fresh_id).is_some()
                || tasks
                    .records()
                    .any(|other| competing(other, &item, &req.block, &id))
            {
                return Err(conflict());
            }
            tasks.allow_pane_registration(Some(&req.block), Some(&id))?;
            let settings = files.consume(&item).map_err(|_| conflict())?;
            let allowed = settings.continue_work
                && item.working
                && prior.as_ref().is_some_and(|task| interrupted(task, &db));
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
            reopen(&mut task, req, pane, &item.account, &item.conversation);
            tasks.upsert(task.clone());
            tasks.flush(&db, Self::now_secs())?;
            Ok((item, task, allowed))
        })
        .await
        .map_err(io::Error::other)??;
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

    fn confirm_rex_pane(&self, item: &Checkpoint, req: &Claim) -> Option<(Pane, bool)> {
        let view = self.inner.rex_client.recovery_view(&req.block)?;
        let pane = view.pane?;
        if pane.foreground != Some(req.pid) || !item.admits(&req.block, &view.server) {
            return None;
        }
        if req.block != item.block {
            let next = item.replacement.as_ref()?;
            if pane.root != Some(req.pid)
                || next.title != pane.label
                || next.session.as_ref().is_some_and(|s| s != &pane.session)
            {
                return None;
            }
        }
        Some((pane, item.after_upgrade(&req.block, &view.server)))
    }
}

type Saved = std::collections::HashMap<String, Checkpoint>;
type Closed = std::collections::HashSet<String>;

fn reopen(
    task: &mut TaskRecord,
    req: Claim,
    pane: Pane,
    account: &vapor_proto::AccountId,
    conversation: &str,
) {
    task.rex_session = pane.session;
    task.rex_window = pane.window;
    task.rex_block = Some(req.block);
    task.session_id = Some(req.session);
    task.pid = Some(req.pid);
    task.attention = None;
    task.state = TaskState::Launching;
    task.headline = "Reopening in Rex".into();
    // Manual resume looks for an owner under this same lock. A fast claim
    // may precede the first native ID report or the sweep that records it.
    crate::tasks::note_conversation(task, task.provider, account, Some(conversation));
    task.updated_at_secs = DaemonState::now_secs();
}

fn interrupted(task: &TaskRecord, db: &vapor_store::VaporStore) -> bool {
    let working = task.attention.is_none()
        && match task.state {
            TaskState::Working => true,
            TaskState::Failed => task
                .facets
                .get(LOST_FACET)
                .is_some_and(|f| f["working"] == true),
            _ => false,
        };
    let (Some(host), Some(session)) = (&task.host_id, &task.session_id) else {
        return false;
    };
    // The person's Off can land after the wrapper's last checkpoint.
    // Read the old binding while holding the task write lock.
    working
        && db
            .session_approval(&vapor_proto::session_approval::Subject {
                host_id: host.0.clone(),
                task_id: task.id.clone(),
                created_at_secs: task.created_at_secs,
                session_id: session.0.clone(),
            })
            .is_ok_and(|(_, enabled)| enabled)
}

pub(super) fn pending(task: &TaskRecord) -> bool {
    task.state == TaskState::Failed
        && task
            .facets
            .get(LOST_FACET)
            .is_some_and(|f| f["rex_recovery"] == true)
}

/// The wrapper recorded that a signal other than a hangup ended it.
fn killed(files: &Recovery, item: &Checkpoint) -> bool {
    files.signal_that_ended(item).is_some()
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Wait,
    Closed,
    Open(RoutePlacement),
}

/// Closing a pane is deliberate when the same server can attest to its
/// disappearance and no signal from elsewhere ended the wrapper. A new server
/// gets the first chance to restore its layout.
fn action(
    old: Option<&vapor_providers::rex_recovery::Server>,
    killed: bool,
    view: &View,
    now: u64,
) -> Action {
    let Some(old) = old else {
        return Action::Wait;
    };
    if view.server.host_id != old.host_id {
        return Action::Wait;
    }
    match (&view.pane, old == &view.server) {
        // A signal from elsewhere ended the wrapper and took the pane with it.
        (None, true) if killed => Action::Open(RoutePlacement::NewSession),
        (None, true) => Action::Closed,
        // Measure from Rex's start, not the loss. Rex may have been offline
        // for hours before it begins to restore the saved layout.
        (None, false) if view.age(now) >= 5 => Action::Open(RoutePlacement::NewSession),
        (Some(p), same) if same || (view.age(now) >= 60 && p.idle_shell) => {
            Action::Open(RoutePlacement::NewWindow {
                session_id: p.session.clone(),
            })
        }
        _ => Action::Wait,
    }
}

fn replacement(
    state: &DaemonState,
    task: &TaskRecord,
    item: &Checkpoint,
    view: View,
    placement: RoutePlacement,
) -> (Replacement, RoutePlan) {
    let name = task.title.trim();
    let name = if vapor_proto::session_views::display_label(name) {
        name.chars().take(36).collect::<String>()
    } else {
        task.provider.as_str().to_owned()
    };
    let title = format!("Recovered · {name}");
    let previous = view
        .pane
        .as_ref()
        .filter(|p| p.idle_shell)
        .and_then(|p| state.previous_label(task, &p.label));
    let reservation = Replacement {
        server: view.server,
        block: item.block.clone(),
        session: view.pane.map(|p| p.session),
        previous,
        title: title.clone(),
    };
    let plan = RoutePlan {
        project: task.project.clone(),
        cwd: item.cwd.clone(),
        session_label: title.clone(),
        window_label: title.clone(),
        pane_label: title,
        placement,
    };
    (reservation, plan)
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
                let item = task
                    .session_id
                    .as_ref()
                    .and_then(|s| files.get(&reference(s)))
                    .filter(|i| eligible(task, i));
                if let Some(item) = item {
                    if check
                        && rex.recovery_view(block).is_some_and(|v| {
                            let killed = killed(&files, &item);
                            action(item.server.as_ref(), killed, &v, 0) == Action::Closed
                        })
                    {
                        closed.insert(block.to_owned());
                    }
                    saved.insert(task.id.clone(), item);
                } else if check && matches!(rex.block_exists(block), Ok(Some(false))) {
                    closed.insert(block.to_owned());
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

    pub(super) fn recover_lost_tabs(&self) -> Option<tokio::task::JoinHandle<()>> {
        let sessions: Vec<_> = self
            .inner
            .tasks
            .read()
            .ok()?
            .records()
            .filter(|t| t.host_id.as_ref() == Some(self.host_id()) && pending(t))
            .filter_map(|t| Some((t.id.clone(), t.session_id.clone()?)))
            .collect();
        if sessions.is_empty() {
            return None;
        }
        let state = self.clone();
        Some(crate::spawn_background(async move {
            for (id, session) in sessions {
                let state = state.clone();
                let _ = crate::blocking::run(move || {
                    let files = Recovery::new(&state.effective_home_dir());
                    let key = reference(&session);
                    let Some(item) = files.get(&key) else { return };
                    if item.host != *state.host_id()
                        || item.server.is_none()
                        || !item.processes_gone()
                    {
                        return;
                    }
                    let Some(view) = state.inner.rex_client.recovery_view(&item.block) else {
                        return;
                    };
                    if item
                        .replacement
                        .as_ref()
                        .is_some_and(|r| !view.server.restarted_from(&r.server))
                    {
                        return;
                    }
                    let killed = killed(&files, &item);
                    let action = action(item.server.as_ref(), killed, &view, Self::now_secs());
                    if action == Action::Wait {
                        return;
                    }
                    // Native restore, manual resume and fallback take turns. Re-read
                    // both the record and the single-use file after contacting Rex.
                    let _resume = state.inner.runtime.conversation_resume_lock.blocking_lock();
                    let task = {
                        let Ok(tasks) = state.inner.tasks.read() else {
                            return;
                        };
                        let Some(task) = tasks.get(&id) else { return };
                        if !pending(&task)
                            || !eligible(&task, &item)
                            || tasks.archiving_sessions.contains(&id)
                            || tasks.controlling_panes.contains(&item.block)
                            || tasks
                                .records()
                                .any(|t| competing(t, &item, &item.block, &id))
                        {
                            return;
                        }
                        task
                    };
                    if let Action::Open(placement) = action {
                        let (next, plan) = replacement(&state, &task, &item, view, placement);
                        let rex = &state.inner.rex_client;
                        if rex.check_launch_available().is_err()
                            || files.reserve_tab(&item, next.clone()).is_err()
                        {
                            return;
                        }
                        if rex.open_recovery_tab(&plan, &key, &next).is_err() {
                            eprintln!("vapord: Rex did not confirm the recovery tab.");
                        }
                    } else if files.consume(&item).is_ok() {
                        let Ok(db) = state.vapor_store() else { return };
                        let Ok(mut tasks) = state.inner.tasks.write() else {
                            return;
                        };
                        if tasks.get(&id).as_ref() != Some(&task) {
                            return;
                        }
                        if let Some(closed) =
                            tasks.close(&id, super::CLOSED_IN_REX, Self::now_secs())
                        {
                            let _ = tasks.flush(&db, Self::now_secs());
                            drop(tasks);
                            state.publish_if_present(closed);
                        }
                    }
                })
                .await;
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vapor_providers::rex_recovery::Server;

    fn server(host: &str, instance: &str) -> Server {
        Server {
            host_id: host.into(),
            instance_id: instance.into(),
        }
    }

    fn working() -> TaskRecord {
        serde_json::from_value(json!({
            "id":"original","host_id":"local","session_id":"before","provider":"claude",
            "account_id":"claude:work","cwd":"/work","project":"project","title":"work","rex_session":"project",
            "prompt":"","headline":"","created_at_secs":2,"updated_at_secs":10,"state":"working"
        })).unwrap()
    }

    #[test]
    fn an_off_decision_after_the_last_working_checkpoint_vetoes_continuation() {
        use vapor_proto::session_approval::Subject;
        let db = vapor_store::VaporStore::open_in_memory("local").unwrap();
        let mut task = working();
        let subject = Subject {
            host_id: "local".into(),
            task_id: task.id.clone(),
            created_at_secs: task.created_at_secs,
            session_id: "before".into(),
        };
        assert!(interrupted(&task, &db));
        assert_eq!(
            db.change_session_approval(&subject, 1, false).unwrap(),
            Some((2, false))
        );
        assert!(!interrupted(&task, &db));
        task.state = TaskState::Failed;
        task.facets
            .insert(LOST_FACET.to_owned(), json!({"working":true}));
        assert!(!interrupted(&task, &db));
        assert_eq!(
            db.change_session_approval(&subject, 2, true).unwrap(),
            Some((3, true))
        );
        assert!(interrupted(&task, &db));
    }

    #[test]
    fn a_quick_claim_owns_the_conversation_before_the_first_child_starts() {
        let id = "11111111-2222-4333-8444-555555555555";
        let mut task = working();
        let req = Claim {
            reference: "ref".into(),
            session: vapor_proto::SessionId("after".into()),
            block: "new".into(),
            pid: 42,
            digest: String::new(),
        };
        let pane = view(&server("local", "new"), Some(false)).pane.unwrap();
        let account = task.account_id.clone().unwrap();
        reopen(&mut task, req, pane, &account, id);
        assert_eq!(task.state, TaskState::Launching);
        assert!(super::super::runs_conversation(&task, id));
    }

    fn view(current: &Server, idle_shell: Option<bool>) -> View {
        serde_json::from_value(json!({
            "server":current, "started":"1970-01-01T00:01:40.001Z",
            "missing":idle_shell.is_none(),
            "pane":idle_shell.map(|idle| json!({
                "label":"shell", "session":"project", "idle_shell":idle
            })),
        }))
        .unwrap()
    }

    #[test]
    fn deliberate_close_and_crash_have_different_recovery_paths() {
        let server = server("local", "first");
        let pending = |pane| action(Some(&server), false, &view(&server, pane), 100);
        assert_eq!(pending(None), Action::Closed);
        for idle in [false, true] {
            assert_eq!(
                pending(Some(idle)),
                Action::Open(RoutePlacement::NewWindow {
                    session_id: "project".into()
                })
            );
        }
    }

    #[test]
    fn a_pane_lost_with_a_wrapper_that_a_signal_ended_is_reopened() {
        let server = server("local", "first");
        let gone = view(&server, None);
        assert_eq!(action(Some(&server), false, &gone, 100), Action::Closed);
        assert_eq!(
            action(Some(&server), true, &gone, 100),
            Action::Open(RoutePlacement::NewSession)
        );
    }

    #[test]
    fn a_new_server_gets_time_to_restore_even_after_a_long_outage() {
        let old = server("local", "first");
        let new = server("local", "second");
        let decide = |pane, now| action(Some(&old), false, &view(&new, pane), now);
        assert_eq!(decide(None, 104), Action::Wait);
        assert_eq!(decide(None, 105), Action::Open(RoutePlacement::NewSession));
        assert_eq!(decide(Some(true), 159), Action::Wait);
        assert_eq!(
            decide(Some(true), 160),
            Action::Open(RoutePlacement::NewWindow {
                session_id: "project".into()
            })
        );
        assert_eq!(decide(Some(false), 300), Action::Wait);
        assert_eq!(action(None, false, &view(&new, None), 300), Action::Wait);
        assert_eq!(
            action(
                Some(&old),
                false,
                &view(&server("other", "second"), None),
                300
            ),
            Action::Wait
        );
    }
}
