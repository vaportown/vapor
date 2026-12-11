// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only this host's current signed-in pairing can carry a paired Sessions view.
use super::{CloudConfig, RelayConfig, load_cloud_config, relay_transport};
use crate::state::DaemonState;
use axum::{Json, body::Bytes, extract::State, http::StatusCode};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use vapor_proto::session_views::{paired::*, *};

fn trusted_origin(cloud: &CloudConfig) -> bool {
    if cloud.relay_url == PAIRED_ISSUER {
        return true;
    }
    #[cfg(test)]
    {
        // The test build can reach only the existing synthetic workerd fixture. A real
        // sign-in always has a vpt_ credential and cannot enter this branch.
        if matches!(
            (
                cloud.token.as_str(),
                cloud.host_id.as_deref(),
                cloud.device_id.as_deref()
            ),
            ("host-token", Some("mac1"), Some("host-token"))
                | ("second-token", Some("linux2"), Some("second-token"))
        ) {
            return cloud
                .relay_url
                .strip_prefix("http://127.0.0.1:")
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port >= 1024);
        }
    }
    false
}

fn pairing(state: &DaemonState) -> Option<CloudConfig> {
    let cloud = load_cloud_config(&state.effective_home_dir())?;
    (trusted_origin(&cloud)
        && !cloud.token.is_empty()
        && cloud.device_id.as_deref().is_some_and(device_identifier)
        && cloud.host_id.as_deref() == Some(state.host_id().0.as_str()))
    .then_some(cloud)
}

fn same_link(state: &DaemonState, cfg: &RelayConfig, device: Option<&str>) -> bool {
    pairing(state).is_some_and(|p| {
        p.host_id.as_deref() == Some(&cfg.host_id)
            && p.relay_url == cfg.relay_url
            && p.token == cfg.token
            && device.is_none_or(|d| p.device_id.as_deref() == Some(d))
    })
}

pub(super) async fn features(state: &DaemonState, cfg: &RelayConfig) -> Vec<&'static str> {
    let (state, cfg) = (state.clone(), cfg.clone());
    if crate::blocking::run(move || same_link(&state, &cfg, None))
        .await
        .unwrap_or(false)
    {
        vec![PAIRED_READ_FEATURE, PAIRED_SUBSCRIPTIONS_FEATURE]
    } else {
        vec![]
    }
}

async fn eligible(cloud: &CloudConfig, id: &str) -> Option<PairedSessionAudience> {
    let origin = cloud.relay_url.parse::<hyper::Uri>().ok()?;
    let (io, _helper) = relay_transport(&cloud.relay_url).await.ok()?;
    let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .ok()?;
    let request = hyper::Request::get(format!(
        "/api/relay/v2/session-views/recipient?device_id={id}"
    ))
    .header("host", origin.authority()?.as_str())
    .header("authorization", format!("Bearer {}", cloud.token))
    .header("connection", "close")
    .body(Empty::<Bytes>::new())
    .ok()?;
    let exchange = async {
        let reply = client.send_request(request).await.ok()?;
        if !reply.status().is_success() {
            return None;
        }
        let bytes = Limited::new(reply.into_body(), 2048)
            .collect()
            .await
            .ok()?
            .to_bytes();
        serde_json::from_slice::<PairedSessionAudience>(&bytes).ok()
    };
    tokio::pin!(connection, exchange);
    tokio::select! { result=&mut exchange => result, _=&mut connection => exchange.await }
}

pub(crate) async fn create(
    State(state): State<DaemonState>,
    Json(d): Json<CreatePairedSessionView>,
) -> Result<Json<SessionViewLocator>, StatusCode> {
    if !device_identifier(&d.device_id) || d.host_id != state.host_id().0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let s = state.clone();
    let cloud = crate::blocking::run(move || pairing(&s))
        .await
        .ok()
        .flatten()
        .ok_or(StatusCode::FORBIDDEN)?;
    let target = tokio::time::timeout(Duration::from_secs(8), eligible(&cloud, &d.device_id))
        .await
        .ok()
        .flatten()
        .ok_or(StatusCode::FORBIDDEN)?;
    if !target.valid()
        || target.device_id != d.device_id
        || target.host_id != d.host_id
        || Some(target.host_device_id.as_str()) != cloud.device_id.as_deref()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    crate::blocking::run(move || {
        if pairing(&state).as_ref() != Some(&cloud) {
            return None;
        }
        let grant = CreateSessionView {
            host_id: d.host_id,
            project: d.project,
            instance_id: d.instance_id,
        };
        state
            .vapor_store()
            .ok()?
            .create_paired_session_view(&grant, &target)
            .ok()
            .flatten()
    })
    .await
    .ok()
    .flatten()
    .map(Json)
    .ok_or(StatusCode::FORBIDDEN)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Watch {
    request: SessionViewRequest,
    cursor: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(super) enum Incoming {
    #[serde(rename = "sessions_view_read")]
    Read {
        request_id: String,
        authority: PairedSessionAudience,
        request: SessionViewRequest,
    },
    #[serde(rename = "sessions_view_check")]
    Check {
        request_id: String,
        authority: PairedSessionAudience,
        watches: Vec<Watch>,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum Outgoing {
    #[serde(rename = "sessions_view_result")]
    Result {
        request_id: String,
        result: SessionViewResult,
    },
    #[serde(rename = "sessions_view_changes")]
    Changes {
        request_id: String,
        dirty: Vec<usize>,
    },
}

fn projected(
    state: &DaemonState,
    target: &PairedSessionAudience,
    req: &SessionViewRequest,
    check: &vapor_store::forum_quotes::TextCheck<'_>,
) -> SessionViewResult {
    let Ok(db) = state.vapor_store() else {
        return SessionViewResult::Unavailable;
    };
    let Ok(result) = db.read_paired_session_view(req, target, check) else {
        return SessionViewResult::Unavailable;
    };
    if let SessionViewResult::Snapshot { cursor, .. } = &result
        && db.paired_session_cursor_current(req, target, cursor) != Ok(true)
    {
        return SessionViewResult::Unavailable;
    }
    result
}

pub(super) async fn answer(
    state: &DaemonState,
    cfg: &RelayConfig,
    incoming: Incoming,
) -> Option<String> {
    let (state, cfg) = (state.clone(), cfg.clone());
    crate::blocking::run(move || {
        let (id, target) = match &incoming {
            Incoming::Read { request_id, authority, .. }
            | Incoming::Check { request_id, authority, .. } => (request_id, authority),
        };
        if !device_identifier(id) || !target.valid() || target.host_id != cfg.host_id {
            return None;
        }
        let target = target.clone();
        let link = || same_link(&state, &cfg, Some(&target.host_device_id));
        let result = match incoming {
            Incoming::Read { request_id, request, .. } => {
                let mut result = SessionViewResult::Unavailable;
                if request.valid() && request.host_id == target.host_id && link() {
                    result = state.with_forum_quote_check(|check| {
                        Ok(projected(&state, &target, &request, check))
                    }).unwrap_or(SessionViewResult::Unavailable);
                    if !link() { result = SessionViewResult::Unavailable; }
                }
                Outgoing::Result { request_id, result }
            }
            Incoming::Check { request_id, watches, .. } => {
                if watches.is_empty() || watches.len() > 8 || watches.iter().any(|w|
                    !w.request.valid() || w.request.host_id != target.host_id || !opaque_id(&w.cursor, "c-")
                ) {
                    return None;
                }
                let all = || (0..watches.len()).collect::<Vec<_>>();
                let dirty = if link() {
                    state.with_forum_quote_check(|check| {
                        let mut dirty = Vec::new();
                        for (i, watch) in watches.iter().enumerate() {
                            let page = projected(&state, &target, &watch.request, check);
                            if !matches!(page, SessionViewResult::Snapshot { cursor, .. } if cursor == watch.cursor) {
                                dirty.push(i);
                            }
                        }
                        Ok(dirty)
                    }).unwrap_or_else(|_| all())
                } else { all() };
                Outgoing::Changes { request_id, dirty }
            }
        };
        serde_json::to_string(&result).ok()
    }).await.ok().flatten()
}
