// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Handle kept Missions only through the local person's host. A scheduled
//! Mission's ledger, dispatch and session-input routes are never fallbacks.

#[cfg(test)]
mod tests;

use super::{DEFAULT_DAEMON_URL, Handle, Requests, VaporClient, local_history_home, oneshot, poll};
use crate::client::{encode_path_segment, local_token_path, read_token};
use std::{path::PathBuf, sync::Arc, time::Duration};
use vapor_proto::missions::local::FEATURE;
use vapor_tui::{
    TuiState,
    app::kept::{Request, Response},
};

const WAIT: Duration = Duration::from_secs(6);
const MAX_BYTES: usize = 256 * 1024;

fn person_home() -> Option<PathBuf> {
    if std::env::var_os("VAPOR_HOST_ID").is_some()
        || std::env::var_os(crate::swap::SESSION_LINES_ENV).is_some()
    {
        return None;
    }
    // Reject agent, account, session, paired and explicitly credentialed clients.
    local_history_home("Kept Missions").ok()
}

async fn supported(client: &VaporClient, host: &str) -> bool {
    if !client.endpoint().is_some_and(|ep| ep.is_local()) {
        return false;
    }
    let Ok((200, bytes)) = client.v2_get("/v2/meta", Duration::from_secs(3)).await else {
        return false;
    };
    bytes.len() <= MAX_BYTES
        && serde_json::from_slice::<vapor_events::Meta>(&bytes)
            .is_ok_and(|m| m.host == host && m.has_feature(FEATURE))
}

async fn local() -> Option<(VaporClient, String, PathBuf)> {
    let home = person_home()?;
    let host = vapor_providers::host_identity::load_host_id(&home)?.0;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None).ok()?;
    supported(&client, &host)
        .await
        .then_some((client, host, home))
}

fn decode(req: &Request, status: u16, bytes: &[u8]) -> Option<Response> {
    match status {
        401 | 403 => return Some(Response::Denied),
        404 | 422 => return Some(Response::Unavailable),
        409 => return Some(Response::Changed),
        429 => return Some(Response::Busy),
        _ => {}
    }
    if bytes.len() > MAX_BYTES {
        return None;
    }
    // Serde structs can also decode positional arrays. Require named fields
    // and then decode from the original bytes so duplicate keys fail.
    let doc: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if !doc.is_object() {
        return None;
    }
    match (req, status) {
        (Request::List { .. }, 200)
            if doc["missions"]
                .as_array()?
                .iter()
                .all(|r| r.is_object() && (r["subject"].is_null() || r["subject"].is_object())) =>
        {
            serde_json::from_slice(bytes).ok().map(Response::Page)
        }
        (Request::Keep(_), 200) if doc["subject"].is_object() => {
            serde_json::from_slice(bytes).ok().map(Response::Kept)
        }
        (Request::Prompt(..), 202) => serde_json::from_slice(bytes).ok().map(Response::Queued),
        _ => None,
    }
}

async fn exchange(
    client: &VaporClient,
    host: &str,
    token: &str,
    req: &Request,
) -> Option<Response> {
    if !client.endpoint().is_some_and(|ep| ep.is_local()) || !req.valid_for(host) {
        return Some(Response::Denied);
    }
    let (path, body) = match req {
        Request::List { after, .. } => {
            let mut path = format!("/v2/missions/kept?host_id={}", encode_path_segment(host));
            if let Some(id) = after {
                path.push_str("&after=");
                path.push_str(id);
            }
            (path, None)
        }
        Request::Keep(k) => (
            "/v2/missions/keep".into(),
            Some(serde_json::to_vec(k).ok()?),
        ),
        Request::Prompt(id, p) => (
            format!("/v2/missions/{id}/prompt"),
            Some(serde_json::to_vec(p).ok()?),
        ),
    };
    let method = if body.is_some() { "POST" } else { "GET" };
    let (status, bytes) = client
        .v2_send(method, &path, body.as_deref(), Some(token), WAIT)
        .await
        .ok()?;
    decode(req, status, &bytes)
}

/// The read-only list follows the same device, feature and token checks as
/// the explicit chooser. Session credentials cannot request this page.
pub(in crate::command) async fn list_page(
    expected: Option<&str>,
    after: Option<&str>,
) -> Option<vapor_proto::missions::local::KeptPage> {
    let (client, host, home) = local().await?;
    if person_home().as_ref() != Some(&home)
        || expected.is_some_and(|h| h != host)
        || (after.is_some() && expected.is_none())
    {
        return None;
    }
    let token = read_token(&local_token_path(&home))?;
    let request = Request::List {
        host: host.clone(),
        after: after.map(str::to_owned),
    };
    let Response::Page(page) = exchange(&client, &host, &token, &request).await? else {
        return None;
    };
    vapor_tui::app::kept::valid_page(&page, &host, after).then_some(page)
}

async fn run(req: &Request) -> Option<Response> {
    let Some((client, host, home)) = local().await else {
        return Some(Response::Unavailable);
    };
    if !req.valid_for(&host) || person_home().as_ref() != Some(&home) {
        return Some(Response::Denied);
    }
    let Some(token) = read_token(&local_token_path(&home)) else {
        return Some(Response::Denied);
    };
    exchange(&client, &host, &token, req).await
}

impl Requests {
    pub(in crate::command) fn discover_kept(&mut self, handle: &Handle) {
        let (tx, rx) = oneshot::channel();
        self.kept_offer = Some((Arc::new(()), rx));
        handle.spawn(async move {
            let host = tokio::time::timeout(WAIT, local())
                .await
                .ok()
                .flatten()
                .map(|(_, host, _)| host);
            let _ = tx.send(host);
        });
    }

    pub(in crate::command) fn kept(&mut self, request: Arc<Request>, handle: &Handle) {
        let (mut tx, rx) = oneshot::channel();
        self.kept = Some((request.clone(), rx));
        handle.spawn(async move {
            let answer = tokio::time::timeout(Duration::from_secs(12), run(&request));
            if matches!(*request, Request::List { .. }) {
                tokio::select! {
                    biased;
                    _=tx.closed()=>{},
                    result=answer=>{let _=tx.send(result.ok().flatten());}
                }
            } else {
                let _ = tx.send(answer.await.ok().flatten());
            }
        });
    }

    pub(super) fn collect_kept(&mut self, state: &mut TuiState) {
        if let Some((_, host)) = poll(&mut self.kept_offer) {
            state.kept_host(host.as_deref());
        }
        if let Some((request, answer)) = poll(&mut self.kept) {
            state.finish_kept(&request, answer.unwrap_or(Response::Unknown));
        }
    }
}
