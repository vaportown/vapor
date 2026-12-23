// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The desktop owns reading order. Only the local daemon and Rex together can
//! establish which live wrapper owns a slot. Never infer either from a label.

use super::{DaemonState, TaskState};
use crate::http::PrivateJson;
use crate::rex_client::{PaneLabels, RexPane};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;
use vapor_proto::rex_grid::{Cell, Grid, MAX_BYTES, Movement, PATH};
use vapor_providers::rex_recovery::PreviousLabel;

/// The facet with the last labels that Vapor gave a session's pane, newest first.
pub(crate) const LABEL: &str = "vapor.label";

#[derive(Default)]
pub(super) struct Presentation {
    link: crate::rex_link::Link,
    /// Held from the look at a session's record until Rex answers, so that the same key never
    /// opens two panes and two starts never make two groups.
    turn: tokio::sync::Mutex<()>,
    pub(super) wake: Notify,
    order: Mutex<Arrangement>,
    labels: Mutex<HashMap<Cell, Label>>,
    writer: tokio::sync::Mutex<()>,
}

struct Label {
    digest: PreviousLabel,
    written: bool,
}

/// An arrangement is a request, not an invariant. Remember which one we
/// applied so a label refresh, a duplicate POST or reopening the window
/// cannot undo a pane move the person made in Rex.
#[derive(Default)]
struct Arrangement {
    ranks: HashMap<Cell, usize>,
    pending: bool,
}

fn session_label(task: &vapor_proto::TaskRecord) -> String {
    // Chapter titles and reply excerpts stay inside the local reader.
    if !task.title.trim().is_empty() {
        task.title.clone()
    } else if !task.project.trim().is_empty() {
        task.project.clone()
    } else {
        "Untitled session".to_owned()
    }
}

pub(crate) fn routes() -> axum::Router<DaemonState> {
    use axum::extract::DefaultBodyLimit;
    axum::Router::new()
        .route(PATH, axum::routing::post(project))
        .layer(DefaultBodyLimit::max(MAX_BYTES))
}

async fn project(
    axum::extract::State(state): axum::extract::State<DaemonState>,
    axum::Extension(guard): axum::Extension<std::sync::Arc<crate::events_v2::Guard>>,
    peer: crate::prompt_history::Origin,
    headers: axum::http::HeaderMap,
    PrivateJson(grid): PrivateJson<Grid>,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let caller = state.clone();
    match crate::blocking::run(move || {
        crate::http::local_person_refusal(&caller, &guard, &headers, peer.map(|p| p.0.0))
    })
    .await
    {
        Ok(None) => (),
        Ok(Some(denied)) => return denied,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
    if grid.host_id != state.host_id().0 {
        return StatusCode::CONFLICT.into_response();
    }
    if !grid.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if let Some(movement) = grid.movement {
        // Serialize with label updates. A delayed gesture expires here.
        // Never store it for a future registration or reconnect.
        let desktop = &state.inner.runtime.panes;
        let Ok(_writer) = tokio::time::timeout(Duration::from_secs(1), desktop.writer.lock()).await
        else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let Some(live) = state.local_panes() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let count = grid.rows.len();
        let mut panes = Vec::with_capacity(count);
        for (rank, cell) in grid.rows.into_iter().enumerate() {
            if !live.contains_key(&cell) {
                return StatusCode::CONFLICT.into_response();
            }
            let previous = match movement {
                Movement::Earlier => (rank + count - 1) % count,
                Movement::Later => (rank + 1) % count,
            };
            panes.push(RexPane {
                block: cell.block_id,
                pid: cell.pid,
                title: None,
                rank: Some(rank),
                previous: Some(previous),
            });
        }
        // Withdraw any older whole-grid request. Retain its identity so
        // duplicate posts from a legacy client cannot reinstate it.
        if let Ok(mut order) = desktop.order.lock() {
            order.pending = false;
        } else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        state.inner.rex_client.present_panes(&panes).await;
        return StatusCode::NO_CONTENT.into_response();
    }
    let Some(live) = state.local_panes() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut ranks = HashMap::new();
    for (rank, cell) in grid.rows.into_iter().enumerate() {
        if !live.contains_key(&cell) {
            return StatusCode::CONFLICT.into_response();
        }
        ranks.insert(cell, rank);
    }
    let panes = &state.inner.runtime.panes;
    let Ok(mut current) = panes.order.lock() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if current.ranks != ranks {
        // Closing a session can shorten the grid without requesting a move.
        // Only compare complete registrations, so a new wrapper in a reused
        // block gets its own placement.
        let mut prior = vec![None; ranks.len()];
        for (cell, position) in &ranks {
            prior[*position] = current.ranks.get(cell).copied();
        }
        let pending = current.pending || prior.contains(&None) || !prior.is_sorted();
        *current = Arrangement { ranks, pending };
        if pending {
            panes.wake.notify_one();
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

impl DaemonState {
    pub(crate) fn rex_link(&self) -> &crate::rex_link::Link {
        &self.inner.runtime.panes.link
    }

    pub(crate) fn session_turn(&self) -> &tokio::sync::Mutex<()> {
        &self.inner.runtime.panes.turn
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
    pub(crate) async fn add_session(&self, record: vapor_proto::TaskRecord) -> std::io::Result<()> {
        let state = self.clone();
        let row = record.clone();
        crate::blocking::run(move || {
            let db = state.vapor_store()?;
            db.create_local_session_task(&state.host_id().0, &row)
                .map_err(std::io::Error::other)
        })
        .await
        .map_err(std::io::Error::other)??;
        if let Ok(mut tasks) = self.inner.tasks.write() {
            tasks.refresh_synced(&record.id, Some(record.clone()));
        }
        self.publish_if_present(record);
        crate::home::touch(self);
        Ok(())
    }

    /// Changes a session's record and tells every reader.
    pub(crate) async fn change_session(
        &self,
        id: &str,
        change: impl FnOnce(&mut vapor_proto::TaskRecord),
    ) {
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

    /// The labels that Vapor gave each pane, and those that it would give now.
    pub(crate) fn pane_labels(&self) -> HashMap<String, Vec<String>> {
        let mut given: HashMap<String, Vec<String>> = HashMap::new();
        self.with_tasks(|tasks| {
            for task in tasks.records() {
                if let Some(block) = &task.rex_block {
                    let labels = given.entry(block.clone()).or_default();
                    labels.push(crate::rex_link::label(&session_label(task)));
                    let known = task.facets.get(LABEL).and_then(|known| known.as_array());
                    let known = known.into_iter().flatten().filter_map(|one| one.as_str());
                    labels.extend(known.map(str::to_owned));
                }
            }
        });
        given
    }

    /// Rex reported its panes. Marks the sessions whose pane the person closed, and those
    /// whose pane is back.
    pub(crate) fn note_panes(
        &self,
        before: Option<&crate::rex_link::Layout>,
        now: &crate::rex_link::Layout,
    ) {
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
                        facets.insert(ENDED.into(), serde_json::json!(ended));
                    }
                    None => {
                        task.facets.remove(ENDED);
                    }
                }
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

    pub(super) fn previous_label(
        &self,
        task: &vapor_proto::TaskRecord,
        label: &str,
    ) -> Option<PreviousLabel> {
        let cell = Cell::registration(task, self.host_id())?;
        let digest = PreviousLabel::of(label);
        (matches!(label, "shell" | "Vapor")
            || label == task.title
            || self
                .inner
                .runtime
                .panes
                .labels
                .lock()
                .ok()?
                .get(&cell)
                .is_some_and(|label| label.written && label.digest == digest))
        .then_some(digest)
    }

    fn record_labels(&self, cells: &[&Cell], panes: &[RexPane], receipt: PaneLabels) {
        let Ok(tasks) = self.inner.tasks.read() else {
            return;
        };
        let Ok(mut labels) = self.inner.runtime.panes.labels.lock() else {
            return;
        };
        for (written, rows) in [(true, receipt.written), (false, receipt.matched)] {
            for row in rows {
                if let (Some(&cell), Some(title)) = (
                    cells.get(row),
                    panes.get(row).and_then(|p| p.title.as_deref()),
                ) {
                    labels.insert(
                        cell.clone(),
                        Label {
                            digest: PreviousLabel::of(title),
                            written,
                        },
                    );
                }
            }
        }
        // Keep the receipt across the transition from working to lost, but
        // never transfer it to another wrapper in the same pane.
        labels.retain(|cell, _| {
            tasks.by_id(&cell.task_id).is_some_and(|task| {
                (!matches!(task.state, TaskState::Failed | TaskState::Exited)
                    || super::rex_recovery::pending(task))
                    && Cell::registration(task, self.host_id()).as_ref() == Some(cell)
            })
        });
    }

    // A pane label depends on its registered session, never on the
    // latest chapter, transcript, or foreground app.
    fn local_panes(&self) -> Option<HashMap<Cell, String>> {
        let tasks = self.inner.tasks.read().ok()?;
        let mut rows = HashMap::new();
        let mut seen = HashSet::new();
        let mut conflicts = HashSet::new();
        for task in tasks.records() {
            if !matches!(task.state, TaskState::Exited | TaskState::Failed)
                && task
                    .host_id
                    .as_ref()
                    .is_none_or(|host| host == self.host_id())
                && let Some(block) = &task.rex_block
                && !seen.insert(block)
            {
                conflicts.insert(block);
            }
            if let Some(cell) = Cell::local(task, self.host_id()) {
                rows.insert(cell, session_label(task));
            }
        }
        rows.retain(|cell, _| !conflicts.contains(&cell.block_id));
        Some(rows)
    }

    pub(crate) async fn present_rex_panes(&self) {
        let desktop = &self.inner.runtime.panes;
        let _writer = desktop.writer.lock().await;
        let snapshot = self.local_panes().unwrap_or_default();
        let mut checked = HashMap::new();
        for (cell, text) in &snapshot {
            if let Ok(Some(title)) = self
                .checked_tidy_name(vapor_search::history::scrub(text))
                .await
            {
                checked.insert(cell, title);
            }
        }
        // A registry check can yield to a newer name, a moved block, or a
        // new owner. Resolve every exact registration again before Rex.
        let Some(live) = self.local_panes() else {
            return;
        };
        checked.retain(|cell, _| live.get(*cell) == snapshot.get(*cell));
        let (cells, panes): (Vec<_>, Vec<_>) = {
            let Ok(mut order) = desktop.order.lock() else {
                return;
            };
            // Wait if a label could not be checked. Consume the request
            // before the call because Rex may have moved panes even if its
            // answer never arrives. Never replay an uncertain swap.
            let arrange =
                order.pending && order.ranks.keys().all(|cell| checked.contains_key(cell));
            if arrange {
                order.pending = false;
            }
            // After a write or an exact match, send only the rank. Leave
            // manual edits alone unless the checked session title changes
            // (including a new redaction).
            let Ok(labels) = desktop.labels.lock() else {
                return;
            };
            checked
                .into_iter()
                .filter_map(|(cell, title)| {
                    let unchanged = labels
                        .get(cell)
                        .is_some_and(|label| label.digest == PreviousLabel::of(&title));
                    let rank = if arrange {
                        order.ranks.get(cell).copied()
                    } else {
                        None
                    };
                    if unchanged && rank.is_none() {
                        return None;
                    }
                    Some((
                        cell,
                        RexPane {
                            block: cell.block_id.clone(),
                            pid: cell.pid,
                            title: (!unchanged).then_some(title),
                            rank,
                            previous: None,
                        },
                    ))
                })
                .unzip()
        };
        let receipt = if panes.is_empty() {
            PaneLabels::default()
        } else {
            self.inner.rex_client.present_panes(&panes).await
        };
        self.record_labels(&cells, &panes, receipt);
    }

    /// Coalesce bursts on one writer. A restart, a delayed wrapper registration,
    /// or an unavailable server needs no further rename to repair its labels.
    pub fn spawn_pane_sync(&self) -> tokio::task::JoinHandle<()> {
        crate::rex_link::keep_open(self);
        let state = self.clone();
        crate::spawn_background(async move {
            loop {
                state.present_rex_panes().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = tokio::time::timeout(
                    Duration::from_secs(28),
                    state.inner.runtime.panes.wake.notified(),
                )
                .await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vapor_proto::TaskRecord;

    fn task(state: &DaemonState, id: &str) -> TaskRecord {
        serde_json::from_value(json!({
            "id":id, "host_id":state.host_id(), "title":"Active topic", "prompt":"private",
            "provider":"codex", "cwd":"/fixture", "project":"example", "rex_session":"",
            "rex_block":format!("block:{id}"), "session_id":id, "pid":1234, "state":"working",
            "headline":"","created_at_secs":1,"updated_at_secs":1,"origin":"terminal"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_terminal_names_a_session_once_across_handoffs_idle_and_restart() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = task(&state, "one");
        row.title = "fixture".into();
        row.prompt.clear();
        row.facets
            .insert("session-art".into(), json!({"source":"fixture"}));
        for (index, signal) in [
            "Claude Code",
            "Improve menu scrolling",
            "Read handoff and resume",
            "Recap harness handoff",
        ]
        .iter()
        .enumerate()
        {
            let fresh = DaemonState::new(Default::default(), None, None);
            let active = if index == 3 { &fresh } else { &state };
            active.set_auto_rename_interval_for_test(Duration::ZERO);
            active.skip_auto_name_for_test();
            active.hold_tasks().upsert(row.clone());
            active.observe_terminal_title(&vapor_proto::SessionId("one".into()), signal);
            active.auto_name_task("one", "terminal_title", None).await;
            active.auto_name_task("one", "idle", None).await;
            row = active.get_task("one").unwrap();
            assert_eq!(active.terminal_title_of("one").as_deref(), Some(*signal));
            assert_eq!(
                row.title,
                if index == 0 {
                    "fixture"
                } else {
                    "Improve menu scrolling"
                }
            );
        }
        // A missing icon may still need a helper, but must never reopen naming.
        row.facets.remove("session-art");
        let answer = state
            .propose_task_name(&row, "terminal_title", true)
            .await
            .unwrap();
        assert!(answer.title.is_none());
    }

    #[test]
    fn a_lost_wrapper_keeps_only_its_last_confirmed_pane_label() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = task(&state, "one");
        let cell = Cell::local(&row, state.host_id()).unwrap();
        let pane = RexPane {
            block: cell.block_id.clone(),
            pid: cell.pid,
            title: Some("Compare café menus".into()),
            rank: None,
            previous: None,
        };
        let label = pane.title.as_ref().unwrap();
        assert_ne!(label, &row.title);
        state.hold_tasks().upsert(row.clone());
        let record = |written| state.record_labels(&[&cell], std::slice::from_ref(&pane), written);
        record(PaneLabels::default());
        assert!(state.previous_label(&row, label).is_none());
        record(PaneLabels {
            matched: vec![0],
            ..Default::default()
        });
        assert!(state.previous_label(&row, label).is_none());
        record(PaneLabels {
            written: vec![0],
            ..Default::default()
        });
        row.state = TaskState::Failed;
        row.facets
            .insert(vapor_proto::LOST_FACET.into(), json!({"rex_recovery":true}));
        state.hold_tasks().upsert(row.clone());
        state.record_labels(&[], &[], PaneLabels::default());
        assert_eq!(
            state.previous_label(&row, label),
            Some(PreviousLabel::of(label))
        );
        assert!(state.previous_label(&row, "Custom").is_none());
        for key in ["pid", "host_id", "rex_block", "session_id", "id"] {
            let mut changed = serde_json::to_value(&row).unwrap();
            changed[key] = if key == "pid" {
                json!(456)
            } else {
                json!("other")
            };
            let changed = serde_json::from_value(changed).unwrap();
            assert!(state.previous_label(&changed, label).is_none());
        }
        let mut closed = row.clone();
        closed.state = TaskState::Exited;
        state.hold_tasks().upsert(closed);
        state.record_labels(&[], &[], PaneLabels::default());
        assert!(state.previous_label(&row, label).is_none());
    }

    #[test]
    fn a_blank_title_never_copies_a_prompt_into_rex() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = task(&state, "one");
        row.title.clear();
        assert_eq!(session_label(&row), "example");
        row.project.clear();
        assert_eq!(session_label(&row), "Untitled session");
    }

    #[test]
    fn a_closed_remote_or_ambiguous_pane_cannot_acquire_a_label() {
        let state = DaemonState::new(Default::default(), None, None);
        for id in [
            "one",
            "two",
            "absent",
            "other",
            "closed",
            "mission-pass",
            "pending",
        ] {
            let mut row = task(&state, id);
            match id {
                "absent" => row.host_id = None,
                "two" => row.rex_block = Some("block:one".into()),
                "other" => row.host_id = Some(vapor_proto::HostId("remote".into())),
                "closed" => row.state = TaskState::Exited,
                "pending" => row.pid = None,
                _ => (),
            }
            state.hold_tasks().upsert(row);
        }
        assert!(state.local_panes().unwrap().is_empty());
        let mut old = task(&state, "two");
        old.state = TaskState::Failed;
        old.rex_block = Some("block:one".into());
        state.hold_tasks().upsert(old);
        let panes = state.local_panes().unwrap();
        assert_eq!(panes.len(), 1);
        assert!(panes.keys().any(|cell| cell.task_id == "one"));
    }

    #[tokio::test]
    async fn a_session_its_wrapper_and_the_relay_cannot_arrange_the_local_desktop() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("local-fixture".into());
        let row = task(&state, "one");
        let cell = Cell::local(&row, state.host_id()).unwrap();
        state.hold_tasks().upsert(row);
        let grid = json!({"host_id":state.host_id(),"rows":[cell]});
        let request = |caller: &str| {
            Request::post(PATH)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {caller}"))
                .body(Body::from(grid.to_string()))
                .unwrap()
        };
        let app = crate::http::router(state.clone());
        let (wrapper, session) = state.tokens().issue("one", "fixture").unwrap().unwrap();
        for caller in [wrapper, session] {
            let reply = app.clone().oneshot(request(&caller)).await.unwrap();
            assert_eq!(reply.status(), StatusCode::FORBIDDEN);
        }
        let relay = crate::http::relay_router(state.clone());
        let reply = relay.oneshot(request("local-fixture")).await.unwrap();
        assert!(!reply.status().is_success());
        assert!(
            state
                .inner
                .runtime
                .panes
                .order
                .lock()
                .unwrap()
                .ranks
                .is_empty()
        );
        let reply = app.oneshot(request("local-fixture")).await.unwrap();
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_rejected_grid_never_reflects_draft_text_or_accepts_duplicate_keys() {
        let state = DaemonState::new(Default::default(), None, None);
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        let duplicate = format!(
            r#"{{"host_id":"{}","rows":[],"rows":[]}}"#,
            state.host_id().0
        );
        let draft = r#"{"host_id":"local","rows":[{"task_id":"a","session_id":"a","block_id":"a","pid":"private draft"}]}"#;
        for (content, input, status) in [
            ("application/json", draft, StatusCode::UNPROCESSABLE_ENTITY),
            (
                "application/json",
                &duplicate,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            ("application/json", "{", StatusCode::BAD_REQUEST),
            // The local page guard rejects form-compatible posts before JSON extraction.
            ("text/plain", draft, StatusCode::FORBIDDEN),
        ] {
            let request = Request::post(PATH)
                .header("authorization", "Bearer person")
                .header("content-type", content)
                .body(Body::from(input.to_owned()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("private draft"));
        }
        assert!(
            state
                .inner
                .runtime
                .panes
                .order
                .lock()
                .unwrap()
                .ranks
                .is_empty()
        );
    }

    #[tokio::test]
    async fn accept_only_the_persons_complete_order_for_current_local_registrations() {
        let state = DaemonState::new(Default::default(), None, None);
        let a = task(&state, "a");
        let mut b = task(&state, "b");
        b.pid = Some(456);
        let first = Cell::local(&a, state.host_id()).unwrap();
        let second = Cell::local(&b, state.host_id()).unwrap();
        state.hold_tasks().upsert(a);
        state.hold_tasks().upsert(b.clone());
        let app = crate::http::router_with_auth(state.clone(), Some("person".into()));
        let submit = |value: Value, authorized: bool| {
            let app = app.clone();
            async move {
                let mut request = Request::post(PATH).header("content-type", "application/json");
                if authorized {
                    request = request.header("authorization", "Bearer person");
                }
                let response = app
                    .oneshot(request.body(Body::from(value.to_string())).unwrap())
                    .await
                    .unwrap();
                response.status()
            }
        };
        let valid = json!({"host_id":state.host_id(),"rows":[&second,&first]});
        assert!(!submit(valid.clone(), false).await.is_success());
        assert_eq!(submit(valid.clone(), true).await, StatusCode::NO_CONTENT);
        assert_eq!(submit(valid.clone(), true).await, StatusCode::NO_CONTENT);
        let mut forged = valid.clone();
        forged["rows"][0]["title"] = json!("override");
        assert!(!submit(forged, true).await.is_success());
        let mut remote = valid.clone();
        remote["host_id"] = json!("remote");
        assert_eq!(submit(remote, true).await, StatusCode::CONFLICT);
        let mut duplicate = valid.clone();
        duplicate["rows"][0] = json!(&first);
        assert_eq!(submit(duplicate, true).await, StatusCode::BAD_REQUEST);
        b.pid = Some(567);
        state.hold_tasks().upsert(b.clone());
        let mut stale = valid;
        stale["rows"].as_array_mut().unwrap().reverse();
        assert_eq!(submit(stale, true).await, StatusCode::CONFLICT);
        let order = state.inner.runtime.panes.order.lock().unwrap();
        assert_eq!(order.ranks.get(&first), Some(&1));
        assert_eq!(order.ranks.get(&second), Some(&0));
        assert!(
            !order
                .ranks
                .contains_key(&Cell::local(&b, state.host_id()).unwrap())
        );
    }
}
