// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sends the screen's state once, then what changes.

use super::read;
use crate::events_v2::Guard;
use crate::state::DaemonState;
use axum::{
    Extension,
    body::{Body, Bytes},
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{convert::Infallible, sync::Arc, time::Duration};
use vapor_proto::home::{FORMAT, Home, HomeEvent};

/// Changes that arrive together travel together.
const SETTLE: Duration = Duration::from_millis(12);

#[derive(serde::Deserialize)]
pub(super) struct Ask {
    format: u32,
}

pub(super) async fn open(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    Query(ask): Query<Ask>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    if let Some(refused) = crate::http::local_person_refusal(&state, &guard, &headers, peer) {
        return refused;
    }
    if ask.format != FORMAT {
        return StatusCode::UPGRADE_REQUIRED.into_response();
    }
    let wake = state.home_signal().subscribe();
    let lines = futures_util::stream::unfold(
        (state, wake, None::<Home>),
        |(state, mut wake, sent)| async {
            let (event, home) = next(&state, &mut wake, sent).await?;
            let mut line = serde_json::to_vec(&event).ok()?;
            line.push(b'\n');
            Some((
                Ok::<_, Infallible>(Bytes::from(line)),
                (state, wake, Some(home)),
            ))
        },
    );
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(lines),
    )
        .into_response()
}

/// Waits until the screen differs from what was sent last.
async fn next(
    state: &DaemonState,
    wake: &mut tokio::sync::watch::Receiver<u64>,
    sent: Option<Home>,
) -> Option<(HomeEvent, Home)> {
    loop {
        if sent.is_some() {
            wake.changed().await.ok()?;
            tokio::time::sleep(SETTLE).await;
        }
        wake.borrow_and_update();
        let reader = state.clone();
        let mut home = crate::blocking::run(move || read(&reader)).await.ok()?;
        let Some(last) = &sent else {
            home.version = 1;
            return Some((HomeEvent::All(Box::new(home.clone())), home));
        };
        if let Some(change) = last.change_to(&home) {
            home.version = change.version;
            return Some((HomeEvent::Change(Box::new(change)), home));
        }
    }
}
