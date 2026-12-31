// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the daemon's records and the panes in Rex say about each other: a pane shows its
//! session's title, and a session knows when its pane was closed.

use super::{DaemonState, PaneControl, TaskState};
use crate::home::actions::{ended, opened_here};
use crate::home::needs::lost;
use crate::rex_link::{self, LabelId, Layout, Shown};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::Notify;
use vapor_core::naming::tidy_title;
use vapor_proto::TaskRecord;
use vapor_proto::home::Role;
use vapor_proto::missions::mission_of;

/// The facet with the labels that Vapor gave a session's pane and tab, as far as Rex may still
/// show them. A person gave every other label.
pub(crate) const LABEL: &str = "vapor.label";

/// The facet of a session whose title is the name that a person gave its tab.
pub(crate) const NAMED: &str = "vapor.named";

#[derive(Default)]
pub(super) struct Presentation {
    link: rex_link::Link,
    ended_with_rex: lost::Named,
    /// A title changed, a session registered, or Rex reported its panes.
    pub(super) wake: Notify,
}

fn session_label(task: &TaskRecord) -> String {
    if !task.title.trim().is_empty() {
        task.title.clone()
    } else if !task.project.trim().is_empty() {
        task.project.clone()
    } else {
        "Untitled session".to_owned()
    }
}

/// What Vapor calls a session's pane.
pub(crate) fn pane_label(task: &TaskRecord) -> String {
    let words = vapor_search::history::scrub(&session_label(task));
    rex_link::label(&tidy_title(&words).unwrap_or(words))
}

fn saved_labels(task: &TaskRecord) -> impl Iterator<Item = LabelId> {
    let known = task.facets.get(LABEL).and_then(|known| known.as_array());
    known.into_iter().flatten().filter_map(LabelId::read)
}

/// Rex can report a new pane before its session has the block ID. In that
/// snapshot even Vapor's opening label looks like a name the person gave it.
pub(crate) fn chosen_label<'a>(task: &TaskRecord, pane: &'a rex_link::Pane) -> Option<&'a str> {
    let name = pane.named.as_deref()?.trim();
    if name.is_empty() {
        return None;
    }
    let id = LabelId::of(name);
    (!saved_labels(task).any(|saved| saved == id)).then_some(name)
}

/// The labels that Vapor gave a session's pane and tab, the newest first.
pub(crate) fn given_labels(task: &TaskRecord) -> Vec<LabelId> {
    let mut labels = vec![LabelId::of(&pane_label(task))];
    for label in saved_labels(task) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

impl DaemonState {
    pub(crate) fn rex_link(&self) -> &crate::rex_link::Link {
        &self.inner.runtime.panes.link
    }

    /// Held while the item about the sessions that ended with Rex is written or carried out.
    pub(crate) fn ended_with_rex(&self) -> &lost::Named {
        &self.inner.runtime.panes.ended_with_rex
    }

    /// Held from the look at a session's record until Rex answers. Without it, the same key
    /// opens two panes, two starts make two groups, and a session that Rex restores after a
    /// restart runs twice.
    pub(crate) fn session_turn(&self) -> &tokio::sync::Mutex<()> {
        &self.inner.runtime.conversation_resume_lock
    }

    pub(crate) fn rex_client(&self) -> &dyn crate::rex_client::RexClient {
        &*self.inner.rex_client
    }

    /// For a thread that must not keep the daemon's state alive.
    pub(crate) fn weak(&self) -> impl Fn() -> Option<Self> + Send + use<> {
        let inner = std::sync::Arc::downgrade(&self.inner);
        move || inner.upgrade().map(|inner| Self { inner })
    }

    /// Writes the record of a new session before anything can run.
    pub(crate) async fn add_session(&self, record: TaskRecord) -> std::io::Result<()> {
        {
            let _persist = self.inner.tasks_persist_lock.lock().await;
            let state = self.clone();
            let row = record.clone();
            crate::blocking::run(move || {
                let db = state.vapor_store()?;
                db.add_task(&row).map_err(std::io::Error::other)
            })
            .await
            .map_err(std::io::Error::other)??;
            if let Ok(mut tasks) = self.inner.tasks.write() {
                tasks.refresh_synced(&record.id, Some(record.clone()));
            }
        }
        self.publish_if_present(record);
        crate::home::touch(self);
        Ok(())
    }

    /// The checkpoint is the only copy of the launch options until this write succeeds.
    pub(crate) async fn save_opening(
        &self,
        before: TaskRecord,
        next: TaskRecord,
    ) -> std::io::Result<TaskRecord> {
        use std::io;

        let state = self.clone();
        let saved = {
            let _persist = self.inner.tasks_persist_lock.lock().await;
            crate::blocking::run(move || {
                let db = state.vapor_store()?;
                let mut tasks = state
                    .inner
                    .tasks
                    .write()
                    .map_err(|_| io::Error::other("task store lock poisoned"))?;
                if tasks.get(&next.id).as_ref() != Some(&before) {
                    return Err(io::Error::other("session changed while reopening"));
                }
                db.upsert_task(&next).map_err(io::Error::other)?;
                tasks.refresh_synced(&next.id, Some(next.clone()));
                Ok(next)
            })
            .await
            .map_err(io::Error::other)??
        };
        self.publish_if_present(saved.clone());
        crate::home::touch(self);
        Ok(saved)
    }

    /// Changes a session's record and tells every reader.
    pub(crate) async fn change_session(&self, id: &str, change: impl FnOnce(&mut TaskRecord)) {
        let changed = {
            let Ok(mut tasks) = self.inner.tasks.write() else {
                return;
            };
            let Some(before) = tasks.get(id) else {
                return;
            };
            let mut task = before.clone();
            change(&mut task);
            if task == before {
                return;
            }
            tasks.upsert(task.clone());
            task
        };
        self.publish_if_present(changed);
        crate::home::touch(self);
        if let Err(error) = self.persist_tasks().await {
            eprintln!("vapord: could not save session {id}: {error}");
        }
    }

    /// The labels that Vapor gave each of these panes, also for sessions that ended there.
    pub(crate) fn pane_labels(
        &self,
        shown: &HashMap<String, Shown>,
    ) -> HashMap<String, Vec<LabelId>> {
        let mut given: HashMap<String, Vec<LabelId>> = HashMap::new();
        self.with_tasks(|tasks| {
            for task in tasks.records() {
                if let Some(block) = &task.rex_block
                    && shown.contains_key(block)
                {
                    let labels = given.entry(block.clone()).or_default();
                    labels.extend(given_labels(task));
                }
            }
        });
        given
    }

    /// Rex reported its panes. Marks the sessions whose pane the person closed, and those
    /// whose pane is back. The name that a person gave a tab goes with it, so the last session
    /// there takes it as its title.
    pub(crate) fn note_panes(&self, before: Option<&Layout>, now: &Layout) {
        use crate::home::actions::{ENDED, Ended};
        let gone = |block: &str| {
            let before = before?;
            let group = &before.pane(block)?.group;
            let others = before.panes.iter().filter(|pane| pane.group == *group);
            let whole = others.count() > 1 && now.groups.iter().all(|g| g.id != *group);
            Some(if whole {
                Ended::GroupClosed
            } else {
                Ended::Closed
            })
        };
        let mut changed = Vec::new();
        if let Ok(mut tasks) = self.inner.tasks.write() {
            for task in tasks.records() {
                let Some(block) = task.rex_block.as_deref() else {
                    continue;
                };
                if matches!(task.state, TaskState::Exited | TaskState::Failed) {
                    let left = now.pane(block).is_none() && gone(block).is_some();
                    if left && lost::marked(task) {
                        // The person closed the shell that Rex put in the session's place.
                        let mut task = task.clone();
                        lost::forget(&mut task);
                        changed.push(task);
                    }
                    continue;
                }
                let noted = task.facets.contains_key(ENDED);
                let ended = match (now.pane(block), noted) {
                    // The person took the close back.
                    (Some(_), true) => None,
                    (None, false) => match gone(block) {
                        Some(ended) => Some(ended),
                        None => continue,
                    },
                    _ => continue,
                };
                let mut task = task.clone();
                match ended {
                    Some(ended) => {
                        let facets = &mut task.facets;
                        facets.insert(ENDED.into(), json!(ended));
                    }
                    None => {
                        task.facets.remove(ENDED);
                        task.facets.remove(crate::home::finish::FACET);
                    }
                }
                changed.push(task);
            }
            let gone = before.into_iter().flat_map(|before| &before.panes);
            for pane in gone.filter(|pane| now.pane(&pane.block).is_none()) {
                let here = |task: &&TaskRecord| task.rex_block.as_ref() == Some(&pane.block);
                let last = tasks.records().filter(here);
                let last = last.max_by_key(|task| task.created_at_secs);
                let Some(last) = last else { continue };
                let Some(name) = chosen_label(last, pane) else {
                    continue;
                };
                let at = changed.iter().position(|task| task.id == last.id);
                let mut task = at.map_or_else(|| last.clone(), |at| changed.swap_remove(at));
                task.title = name.to_owned();
                task.facets.insert(NAMED.into(), json!(true));
                changed.push(task);
            }
            for task in &changed {
                tasks.upsert(task.clone());
            }
        }
        if changed.is_empty() {
            return;
        }
        for task in changed {
            self.publish_if_present(task);
        }
        let state = self.clone();
        crate::spawn_background(async move {
            if let Err(error) = state.persist_tasks().await {
                eprintln!("vapord: could not save which sessions were closed: {error}");
            }
        });
    }

    /// Gives each running session's pane the session's title, unless the person named the pane.
    pub(crate) async fn present_rex_panes(&self) {
        let shown = rex_link::shown(self);
        let given = self.pane_labels(&shown);
        let running = self.with_tasks(|tasks| {
            let here = |task: &&TaskRecord| {
                task.host_id.as_ref() == Some(self.host_id()) && ended(task).is_none()
            };
            let running = tasks.records().filter(here);
            running.map(|task| task.id.clone()).collect::<Vec<_>>()
        });
        for id in running.unwrap_or_default() {
            // The pane before this one took a moment, and the record may have changed.
            let Some(task) = self.get_task(&id) else {
                continue;
            };
            let (Some(block), Some(pid)) = (&task.rex_block, task.pid) else {
                continue;
            };
            let (Some(shown), Some(given)) = (shown.get(block), given.get(block)) else {
                continue;
            };
            let Some(change) = shown.relabel(pane_label(&task), given) else {
                continue;
            };
            // Written down first. After a crash the label must not look like the person's.
            let known = json!(change.known);
            let remember = |task: &mut TaskRecord| {
                task.facets.insert(LABEL.into(), known);
            };
            self.change_session(&id, remember).await;
            rex_link::write_label(self, block, pid, &change).await;
        }
    }

    /// A local session that ended. Recovery can still claim its pane.
    pub(crate) fn finished_here(&self, task: &TaskRecord) -> bool {
        task.host_id.as_ref() == Some(self.host_id())
            && matches!(task.state, TaskState::Exited | TaskState::Failed)
    }

    /// [sessions.rex-untouched] [missions.recover] The manager handles worker
    /// failures. Leave chat and personal errors readable for five minutes.
    pub(crate) async fn sweep_panes(&self, now: u64) {
        crate::home::actions::reap_starts(self, now).await;
        let Some((layout, mut receipts)) = rex_link::session_panes(self, now) else {
            return;
        };
        let ready = |task: &TaskRecord| {
            self.finished_here(task)
                && !lost::pending(task)
                && !lost::marked(task)
                && (task.state == TaskState::Exited
                    || matches!(mission_of(task), Some((_, Role::Worker)))
                    || now.saturating_sub(task.updated_at_secs) >= rex_link::KEEP_ERROR_SECS)
        };
        // A block can outlive its task. A task can also predate the separate
        // opening receipt. Either identifies an exact block in its original group.
        let visible: HashSet<_> = layout.panes.iter().map(|p| &p.block).collect();
        let mut busy = HashSet::new();
        let Some(()) = self.with_tasks(|tasks| {
            for task in tasks.records() {
                let Some(block) = task.rex_block.as_ref().filter(|b| visible.contains(*b)) else {
                    continue;
                };
                if !ready(task) {
                    busy.insert(block.clone());
                } else if opened_here(task) {
                    receipts
                        .entry(block.clone())
                        .or_insert_with(|| task.rex_session.clone());
                }
            }
        }) else {
            return;
        };
        for pane in &layout.panes {
            if busy.contains(&pane.block) || receipts.get(&pane.block) != Some(&pane.group) {
                continue;
            }
            // Recheck all claimants after each await. A concurrent reopen
            // takes the session lock, and a registration honors PaneControl.
            let _turn = self.session_turn().lock().await;
            let _guard = {
                let Ok(mut tasks) = self.inner.tasks.write() else {
                    return;
                };
                if tasks
                    .records()
                    .any(|task| task.rex_block.as_ref() == Some(&pane.block) && !ready(task))
                    || !tasks.controlling_panes.insert(pane.block.clone())
                {
                    continue;
                }
                PaneControl {
                    store: self.inner.tasks.clone(),
                    block: Some(pane.block.clone()),
                    archive_task: None,
                }
            };
            rex_link::close_ended(self, pane).await;
        }
    }

    /// Keeps the connection to Rex open, and the panes' titles right.
    pub fn spawn_pane_sync(&self) -> tokio::task::JoinHandle<()> {
        rex_link::keep_open(self);
        let state = self.clone();
        crate::spawn_background(async move {
            let titles = async {
                loop {
                    state.present_rex_panes().await;
                    // Rex reports each step while the person drags a divider.
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    state.inner.runtime.panes.wake.notified().await;
                }
            };
            let sweep = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    state.sweep_panes(Self::now_secs()).await;
                }
            };
            tokio::join!(titles, sweep);
        })
    }

    /// Rex reported its panes, so a title may be due.
    pub(crate) fn wake_titles(&self) {
        self.inner.runtime.panes.wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex_link::tests::{FakeRex, reported, until};
    use serde_json::Value;
    use vapor_proto::home::Rex;

    /// A running session with the title `New title`, in the pane `id`.
    fn task(state: &DaemonState, id: &str) -> TaskRecord {
        serde_json::from_value(json!({
            "id": id, "host_id": state.host_id(), "title": "New title", "prompt": "private",
            "provider": "codex", "cwd": "/fixture", "project": "example", "rex_session": "",
            "rex_block": id, "session_id": id, "pid": 1234, "state": "working", "headline": "",
            "created_at_secs": 1, "updated_at_secs": 1, "origin": "terminal",
        }))
        .unwrap()
    }

    /// One group. Each pane has a tab for itself: its block, its label, and the tab's label.
    fn group(panes: &[[&str; 3]]) -> Value {
        let tabs = panes.iter().map(|[block, label, tab]| {
            json!({"id": format!("tab-{block}"), "name": tab, "panes": [
                {"block": block, "label": label, "layer": 1, "x": 0, "y": 0},
            ]})
        });
        json!([{"id": "s-1", "name": "Work", "tabs": tabs.collect::<Vec<_>>()}])
    }

    // [sessions.rex-untouched] [sessions.reopen] [missions.recover]
    #[tokio::test]
    async fn sweep_panes_retries_only_finished_local_openings_and_preserves_history() {
        use crate::rex_link::tests::{list, willing};
        let fake = FakeRex::new();
        let state = fake.daemon();
        let panes = [
            "done", "worker", "chat", "personal", "idle", "starting", "recover", "away", "manual",
            "shared",
        ];
        for block in panes {
            let mut row = task(&state, block);
            row.rex_session = "s-1".into();
            row.state = match block {
                "idle" => TaskState::Idle,
                "starting" => TaskState::Launching,
                "worker" | "chat" | "personal" | "recover" => TaskState::Failed,
                _ => TaskState::Exited,
            };
            if block != "manual" {
                row.facets.insert("vapor.opening".into(), json!(block));
            }
            match block {
                "away" => row.host_id = Some(vapor_proto::HostId("other".into())),
                "recover" => {
                    row.facets
                        .insert(vapor_proto::LOST_FACET.into(), json!({"rex_recovery":true}));
                }
                "worker" | "chat" => {
                    let role = if block == "worker" {
                        Role::Worker
                    } else {
                        Role::Chat
                    };
                    row.facets.insert(
                        vapor_proto::missions::FACET.into(),
                        vapor_proto::missions::facet_in("m", role, None),
                    );
                }
                _ => {}
            }
            state.hold_tasks().upsert(row);
        }
        let mut replacement = task(&state, "next");
        replacement.rex_block = Some("shared".into());
        state.hold_tasks().upsert(replacement);
        let before = state.hold_tasks().list();
        let groups = group(&panes.map(|block| [block, "shell", "main"]));
        let mut first = true;
        let rex = fake.serve(groups, move |ask| {
            if std::mem::take(&mut first) {
                return Some(json!({"no": "code=timeout"}));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        state.sweep_panes(10).await;
        let asked = list(&rex);
        assert_eq!(
            asked.iter().map(|q| &q["block"]).collect::<Vec<_>>(),
            ["done", "worker"],
            "the manager handles its failures, while chat and personal errors stay readable"
        );
        state.sweep_panes(601).await;
        let asked = list(&rex);
        assert!(
            asked
                .iter()
                .all(|q| q["run"] == "close" && q["ended_only"] == true)
        );
        let mut targets: Vec<_> = asked.iter().map(|a| a["block"].as_str().unwrap()).collect();
        targets.sort_unstable();
        assert_eq!(
            targets,
            ["chat", "done", "done", "personal", "worker", "worker"]
        );
        assert_eq!(state.hold_tasks().list(), before);

        // New wrappers take both panes after the snapshot but before the close.
        let turn = state.session_turn().lock().await;
        let sweep = state.sweep_panes(10);
        tokio::pin!(sweep);
        tokio::select! {
            biased;
            () = &mut sweep => panic!("cleanup skipped the opening lock"),
            () = std::future::ready(()) => {}
        }
        for block in ["done", "worker"] {
            let mut other = task(&state, &format!("replacement-{block}"));
            other.rex_block = Some(block.into());
            state.hold_tasks().upsert(other);
        }
        drop(turn);
        sweep.await;
        assert_eq!(list(&rex), asked);
    }

    #[tokio::test]
    async fn a_pane_shows_its_sessions_title_unless_the_person_named_it() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        for id in ["opened", "typed", "named", "tab", "right", "later"] {
            let mut task = task(&state, id);
            task.facets.insert(LABEL.into(), json!(["Old title"]));
            state.hold_tasks().upsert(task);
        }
        // An earlier session ended in the pane `later`.
        let mut before = task(&state, "before");
        before.title = "Earlier work".into();
        before.rex_block = Some("later".into());
        before.state = TaskState::Exited;
        state.hold_tasks().upsert(before);

        let mut now = [
            ["opened", "Old title", "Old title"],
            ["typed", "shell", "Window 01a2b3c4"],
            ["named", "My pane", "main"],
            ["tab", "Old title", "My tab"],
            ["right", "New title", "New title"],
            ["later", "Earlier work", "main"],
        ];
        let rex = fake.serve(group(&now), move |ask| {
            let pane = now.iter_mut().find(|pane| ask["block"] == pane[0]).unwrap();
            pane[1] = "New title";
            if ask.get("tab").is_some() {
                pane[2] = "New title";
            }
            Some(json!({"done": {"written": true}, "layout": {"groups": group(&now)}}))
        });
        until(&state, Rex::Connected).await;
        state.present_rex_panes().await;
        let mut asked = rex.lock().unwrap().clone();
        asked.sort_by_key(|ask| ask["block"].to_string());
        let written = |ask: &Value| {
            assert_eq!((&ask["run"], &ask["pid"]), (&json!("label"), &json!(1234)));
            assert_eq!(
                (&ask["group"], &ask["label"]),
                (&json!("s-1"), &json!("New title"))
            );
            (ask["block"].clone(), ask.get("tab").cloned())
        };
        let written: Vec<_> = asked.iter().map(written).collect();
        // The person opened the tabs of `later` and `typed`, so Rex's labels stay there.
        let opened = (json!("opened"), Some(json!("tab-opened")));
        assert_eq!(
            written,
            [(json!("later"), None), opened, (json!("typed"), None)]
        );

        // It finds its own label again, also after a restart.
        let known = |id: &str| state.get_task(id).unwrap().facets[LABEL].clone();
        assert_eq!(
            known("opened"),
            json!(["New title", "Old title"].map(LabelId::of))
        );
        assert_eq!(
            known("later"),
            json!(["New title", "Earlier work"].map(LabelId::of))
        );

        let given = ["New title", "Old title", "Earlier work"].map(LabelId::of);
        let done = |block: &str| {
            let shown = rex_link::shown(&state);
            shown[block].relabel("New title".into(), &given).is_none()
        };
        reported(&state, || {
            ["opened", "typed", "later"].into_iter().all(done)
        })
        .await;
        state.present_rex_panes().await;
        assert_eq!(rex.lock().unwrap().len(), 3, "it wrote a title twice");
    }

    #[tokio::test]
    async fn the_name_of_a_closed_tab_stays_with_its_last_session() {
        let pane = |block: &str, named: Option<&str>| rex_link::Pane {
            block: block.into(),
            group: "s-1".into(),
            tab: block.into(),
            order: 0,
            named: named.map(str::to_owned),
        };
        let layout = |panes| Layout {
            groups: Vec::new(),
            panes,
        };
        // A client may end before its pane closes.
        for ends in [TaskState::Working, TaskState::Exited] {
            let state = DaemonState::new(Default::default(), None, None);
            let row = |id: &str, block: &str, now, at| TaskRecord {
                rex_block: Some(block.into()),
                state: now,
                created_at_secs: at,
                ..task(&state, id)
            };
            for row in [
                row("last", "b-1", ends, 2),
                row("before", "b-1", TaskState::Exited, 1),
                row("blank", "b-2", ends, 1),
                row("open", "b-3", ends, 1),
            ] {
                state.hold_tasks().upsert(row);
            }
            let open = pane("b-3", Some("Mine too"));
            let before = layout(vec![
                pane("b-1", Some("My fix ")),
                pane("b-2", Some(" ")),
                open.clone(),
            ]);
            state.note_panes(Some(&before), &layout(vec![open]));
            let title = |id: &str| state.get_task(id).unwrap().title;
            assert_eq!(title("last"), "My fix");
            for id in ["before", "blank", "open"] {
                assert_eq!(title(id), "New title");
            }
            // The tab in which it goes on gets the name, too.
            assert_eq!(pane_label(&state.get_task("last").unwrap()), "My fix");
        }
    }

    #[test]
    fn a_blank_title_never_copies_a_prompt_into_rex() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = task(&state, "one");
        row.title.clear();
        assert_eq!(pane_label(&row), "example");
        row.project.clear();
        assert_eq!(pane_label(&row), "Untitled session");
    }
}
