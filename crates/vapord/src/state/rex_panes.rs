// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The desktop owns reading order. Only the local daemon and Rex together can
//! establish which live wrapper owns a slot. Never infer either from a label.

use super::{DaemonState, TaskState};
use crate::rex_client::RexPane;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;
use vapor_proto::rex_grid::{Cell, Grid, MAX_BYTES, PATH};
use vapor_store::ChapterBinding;

#[derive(Default)]
pub(super) struct Presentation {
    pub(super) wake: Notify,
    order: Mutex<HashMap<Cell, usize>>,
    titles: tokio::sync::Mutex<crate::prompt_history::PaneTitles>,
}

#[derive(PartialEq, Eq)]
struct Topic {
    fallback: String,
    binding: Option<ChapterBinding>,
}

impl Topic {
    fn new(task: &vapor_proto::TaskRecord, cell: &Cell) -> Self {
        let provider = task.provider.as_str();
        let binding = task
            .facets
            .get(vapor_proto::NATIVE_SESSION_FACET)
            .filter(|facet| facet["provider"].as_str() == Some(provider))
            .and_then(|facet| facet["id"].as_str())
            .filter(|id| vapor_proto::is_conversation_id(id))
            .map(|native| ChapterBinding {
                provider: provider.into(),
                wrapper: Some(cell.session_id.clone()),
                native: Some(native.into()),
                project: task.project.clone(),
            });
        Self {
            fallback: if task.title.trim().is_empty() {
                // The request and a reply excerpt stay inside the reader.
                if task.project.trim().is_empty() {
                    "Untitled session".to_owned()
                } else {
                    task.project.clone()
                }
            } else {
                task.title.clone()
            },
            binding,
        }
    }
}

pub(crate) fn routes() -> axum::Router<DaemonState> {
    use axum::extract::DefaultBodyLimit;
    axum::Router::new()
        .route(PATH, axum::routing::post(project))
        .layer(DefaultBodyLimit::max(MAX_BYTES))
}

// spec[impl session.grid.stable-order] spec[impl session.grid.pin]
async fn project(
    axum::extract::State(state): axum::extract::State<DaemonState>,
    axum::Extension(guard): axum::Extension<std::sync::Arc<crate::events_v2::Guard>>,
    peer: crate::prompt_history::Origin,
    headers: axum::http::HeaderMap,
    axum::Json(grid): axum::Json<Grid>,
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
    if *current != ranks {
        *current = ranks;
        panes.wake.notify_one();
    }
    StatusCode::NO_CONTENT.into_response()
}

impl DaemonState {
    pub(crate) fn pane_titles_changed(&self) {
        self.inner.runtime.panes.wake.notify_one();
    }

    // Copy only the displayed topic and the identity needed to reject a
    // conversation replacement, even if its wrapper and pane stay open.
    fn local_panes(&self) -> Option<HashMap<Cell, Topic>> {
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
                let topic = Topic::new(task, &cell);
                rows.insert(cell, topic);
            }
        }
        rows.retain(|cell, _| !conflicts.contains(&cell.block_id));
        Some(rows)
    }

    // spec[impl session.title.automatic] spec[impl session.title.regenerated]
    // spec[impl session.title.fallback-scrubbed]
    pub(crate) async fn present_rex_panes(&self) {
        let mut titles = self.inner.runtime.panes.titles.lock().await;
        let snapshot = self.local_panes().unwrap_or_default();
        titles
            .refresh(
                self,
                snapshot
                    .iter()
                    .filter_map(|(cell, topic)| Some((cell.clone(), topic.binding.clone()?)))
                    .collect(),
            )
            .await;
        let mut checked = Vec::new();
        for (cell, topic) in &snapshot {
            let generated = titles.get(cell, topic.binding.as_ref());
            let label = match generated {
                Some(text) => self.checked_name_text(text.to_owned()).await.ok(),
                None => self
                    .checked_tidy_name(vapor_search::history::scrub(&topic.fallback))
                    .await
                    .ok()
                    .flatten(),
            };
            if let Some(label) = label.filter(|s| !s.trim().is_empty() && s.chars().count() <= 96) {
                checked.push((cell, label, generated.is_some()));
            }
        }
        titles.recheck(self).await;
        // Registry reads can yield to a newer name, a moved block, or a new
        // owner. Resolve the exact binding again before starting Rex.
        let Some(live) = self.local_panes() else {
            return;
        };
        let panes: Vec<_> = {
            let Ok(order) = self.inner.runtime.panes.order.lock() else {
                return;
            };
            checked
                .into_iter()
                .filter_map(|(cell, title, generated)| {
                    let topic = live.get(cell)?;
                    if Some(topic) != snapshot.get(cell)
                        || (generated && titles.get(cell, topic.binding.as_ref()).is_none())
                    {
                        return None;
                    }
                    Some(RexPane {
                        block: cell.block_id.clone(),
                        pid: cell.pid,
                        title,
                        rank: order.get(cell).copied(),
                    })
                })
                .collect()
        };
        drop(titles);
        if !panes.is_empty() {
            self.inner.rex_client.present_panes(&panes).await;
        }
    }

    /// Coalesce bursts on one writer. A restart, a delayed wrapper registration,
    /// or an unavailable server needs no further rename to repair its labels.
    pub fn spawn_pane_sync(&self) -> tokio::task::JoinHandle<()> {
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

    #[test]
    fn a_blank_title_never_copies_a_prompt_into_rex() {
        let state = DaemonState::new(Default::default(), None, None);
        let mut row = task(&state, "one");
        let cell = Cell::local(&row, state.host_id()).unwrap();
        row.title.clear();
        assert_eq!(Topic::new(&row, &cell).fallback, "example");
        row.project.clear();
        assert_eq!(Topic::new(&row, &cell).fallback, "Untitled session");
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
        assert!(state.inner.runtime.panes.order.lock().unwrap().is_empty());
        let reply = app.oneshot(request("local-fixture")).await.unwrap();
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
    }

    // spec[verify session.grid.pin] spec[verify session.grid.stable-order]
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
        assert_eq!(order.get(&first), Some(&1));
        assert_eq!(order.get(&second), Some(&0));
        assert!(!order.contains_key(&Cell::local(&b, state.host_id()).unwrap()));
    }
}
