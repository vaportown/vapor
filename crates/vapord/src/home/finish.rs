// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A completed turn is only a proposal. The wrapper checks silence and the
//! prompt, the daemon checks the conversation and its obligations, and Rex
//! owns the last check of the background pane. Never replay a proposal.

use super::{No, Reply, actions, live::Sights, needs, recent, sessions};
use crate::{DaemonState, http::PrivateJson, prompt_history::Origin, rex_link, tokens::Writer};
use axum::{Extension, extract::State, http::StatusCode};
use serde_json::json;
use vapor_proto::{
    NATIVE_SESSION_FACET, TaskRecord, TaskState,
    home::{HomeReply, Refusal, TurnEnd},
    missions::mission_of,
    settings::Setting,
    work::Finish,
};

pub(crate) const FACET: &str = "vapor.finished";

/// Archive and reread are bound to this particular close, never a later run.
pub(super) fn receipt(task: &TaskRecord) -> Option<(u64, [u8; 32])> {
    let stored = task.facets.get(FACET)?;
    if actions::ended(task) != Some(actions::Ended::Closed) {
        return None;
    }
    let digest = serde_json::from_value(stored.get("digest")?.clone()).ok()?;
    Some((stored.get("at")?.as_u64()?, digest))
}

pub(super) fn mark(task: &mut TaskRecord, at: u64, digest: [u8; 32]) {
    task.facets
        .insert(actions::ENDED.into(), json!(actions::Ended::Closed));
    task.facets
        .insert(FACET.into(), json!({"at":at,"digest":digest}));
}

pub(super) async fn archive(state: &DaemonState, id: &str, updated: u64) -> Reply {
    let _turn = state.session_turn().lock().await;
    let before = state
        .get_task(id)
        .filter(|task| {
            sessions::is_here(state, task) && receipt(task).is_some_and(|(at, _)| at == updated)
        })
        .ok_or_else(|| No::new(Refusal::Changed, "The session changed. Select it again."))?;
    let mut next = before.clone();
    next.facets.remove(FACET);
    state.save_opening(before, next).await.map_err(|_| {
        No::new(
            Refusal::Failed,
            "Vapor couldn't archive the session. Try again.",
        )
    })?;
    Ok(HomeReply::Done)
}

fn fresh(proposal: &Finish) -> bool {
    crate::events_v2::now()
        .millis()
        .checked_sub(proposal.observed_ms)
        .is_some_and(|ms| ms <= 1_000)
}

/// [sessions.open] A merge can finish while another job or question keeps
/// the turn open. Asking for a recap and closing a pane both need a quiet turn.
pub(crate) fn settled(state: &DaemonState, task: &TaskRecord, wrapper: &str) -> bool {
    task.state == TaskState::Idle
        && task.attention.is_none()
        && !state.home_signal().looks.working_in(&task.id)
        && task.host_id.as_ref() == Some(state.host_id())
        && task.session_id.as_ref().is_some_and(|s| s.0 == wrapper)
        && actions::ended(task).is_none()
        && mission_of(task).is_none()
        && !task.uses_connection()
        && !crate::tasks::cut_off(task)
        && ![TurnEnd::Checking, TurnEnd::Input]
            .iter()
            .any(|end| task.headline == end.label())
        && matches!(Sights::read(state, &task.id), (0, None))
}

fn eligible(state: &DaemonState, task: &TaskRecord, wrapper: &str, pid: u32) -> bool {
    settled(state, task, wrapper)
        && task.pid == Some(pid)
        && sessions::client(task) != vapor_proto::home::Client::OpenCode
        && actions::opened_here(task)
        && actions::conversation(task).is_some_and(|(native, account)| {
            !account.is_empty()
                && state.with_tasks(|tasks| {
                    !tasks.records().any(|other| {
                        other.id != task.id
                            && sessions::is_here(state, other)
                            && actions::ended(other).is_none()
                            && crate::state::runs_conversation(other, native)
                    })
                }) == Some(true)
        })
        && !task.facets.contains_key(vapor_proto::RESUME_FACET)
}

pub(crate) async fn propose(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(proposal): PrivateJson<Finish>,
) -> Result<StatusCode, StatusCode> {
    let Writer::Wrapper { session } = writer else {
        return Err(StatusCode::FORBIDDEN);
    };
    let peer = peer.map(|p| p.0.0);
    if !fresh(&proposal) || !proposal.reviewed {
        return Err(StatusCode::CONFLICT);
    }
    let scope = state.clone();
    let (id, pid, wrapper) = crate::blocking::run(move || {
        let (id, pid) =
            needs::verified_wrapper(&scope, &session, peer).ok_or(StatusCode::FORBIDDEN)?;
        Ok::<_, StatusCode>((id, pid, session))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    // Closing the pane can drop the wrapper's HTTP connection. Check that
    // the caller is present before sending the close, then let the daemon
    // keep the reservation until Rex answers and the receipt is saved.
    let (caller, _request) = tokio::sync::oneshot::channel::<()>();
    crate::spawn_background(async move {
        let _turn = state.session_turn().lock().await;
        if caller.is_closed() || !fresh(&proposal) {
            return Err(StatusCode::CONFLICT);
        }
        let current = state.get_task(&id).ok_or(StatusCode::GONE)?;
        let block = current.rex_block.as_deref().ok_or(StatusCode::CONFLICT)?;
        let host = state.clone();
        let old = current.clone();
        let saved = proposal.digest;
        let _pane = crate::blocking::run(move || {
            // Check the transcript before reserving the pane. A rule added since
            // launch can prevent reopening this login.
            if !crate::settings::is_on(&host, Setting::CloseFinished)
                || !eligible(&host, &old, &wrapper, pid)
                || super::connections::unbound(&host, &old.cwd).is_err()
                || !recent::matches_finish(&host, &old.id, proposal.asked, saved)
                || needs::read(&host)
                    .iter()
                    .any(|n| n.session.as_deref() == Some(&old.id))
            {
                return None;
            }
            // Only the reservation survives the round trip to Rex.
            let pane = host.reserve_finish(&old)?;
            crate::settings::is_on(&host, Setting::CloseFinished).then_some(pane)
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::CONFLICT)?;
        let current_request = || {
            !caller.is_closed()
                && fresh(&proposal)
                && state.get_task(&id).as_ref() == Some(&current)
                && !state.home_signal().looks.working_in(&id)
        };
        if !rex_link::layout(&state).is_some_and(|layout| {
            layout
                .pane(block)
                .is_some_and(|pane| pane.group == current.rex_session)
        }) || !rex_link::finish(&state, block, pid, current_request).await
        {
            return Err(StatusCode::CONFLICT);
        }
        // Rex can notify the feed of the close before replying. An undo or a
        // different opening must never inherit the receipt.
        state
            .change_session(&id, |task| {
                if task.session_id == current.session_id
                    && task.rex_block == current.rex_block
                    && task.facets.get(NATIVE_SESSION_FACET)
                        == current.facets.get(NATIVE_SESSION_FACET)
                    && matches!(task.state, TaskState::Idle | TaskState::Exited)
                    && task.attention.is_none()
                {
                    mark(task, DaemonState::now_secs(), saved);
                }
            })
            .await;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

#[cfg(test)]
#[path = "finish_tests.rs"]
mod tests;
