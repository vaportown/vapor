// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The Browser companion lives on this desktop. A shared panel can name a
//! tab but cannot choose an endpoint, send a credential or open a window.

use crate::{
    client::{
        DEFAULT_DAEMON_URL, DaemonEndpoint, VaporClient, http_request_async_with_timeout,
        local_person_home,
    },
    doctor::DEFAULT_BROWSER_URL,
};
use std::{ffi::OsString, future::poll_fn, pin::pin, task::Poll, time::Duration};
use vapor_proto::panel::Panel;
use vapor_tui::app::panel::browser::{Answer, Page, Query};

async fn rpc(endpoint: &DaemonEndpoint, body: &[u8], timely: impl Fn() -> bool) -> Option<Vec<u8>> {
    let mut request = pin!(http_request_async_with_timeout(
        endpoint,
        "POST",
        "/rpc",
        Some(body),
        Duration::from_millis(2500),
    ));
    // Recheck the original gesture on every resume, including after connect.
    // The task timeout alone starts too late if the process was suspended.
    let response = poll_fn(|cx| {
        if !timely() {
            return Poll::Ready(None);
        }
        request.as_mut().poll(cx).map(Result::ok)
    })
    .await?;
    (response.status == 200 && response.body.len() <= 768 * 1024).then_some(response.body)
}

async fn current(query: &Query, host: &VaporClient, endpoint: &DaemonEndpoint) -> Option<Page> {
    let tabs = rpc(endpoint, LIST, || query.timely()).await?;
    let rows = host.list_tasks().await.ok()?;
    let page = query.resolve(&rows, &tabs)?;
    let body = serde_json::to_vec(query.subject()).ok()?;
    let fresh = crate::sessions_view::person_view_bytes("/v1/panel/read", &body)
        .await
        .ok()?;
    if fresh.len() > 65536 {
        return None;
    }
    let panel: Panel = serde_json::from_slice(&fresh).ok()?;
    query.still_pinned(&panel).then_some(page)
}

const LIST: &[u8] = br#"{"sessionTabs":{}}"#;

fn local_display(get: impl Fn(&str) -> Option<OsString>) -> bool {
    !["SSH_TTY", "SSH_CLIENT", "SSH_CONNECTION"]
        .iter()
        .any(|key| get(key).is_some())
        && get("VAPOR_BROWSER_URL").is_none_or(|s| s == DEFAULT_BROWSER_URL)
}

pub(super) async fn read(query: &Query) -> Option<Answer> {
    if !super::super::personal_workspace() || !local_display(|key| std::env::var_os(key)) {
        return None;
    }
    local_person_home("Browser tab").ok()?;
    let host = VaporClient::new(DEFAULT_DAEMON_URL, None).ok()?;
    let endpoint = DaemonEndpoint::parse(DEFAULT_BROWSER_URL).ok()?;
    let page = current(query, &host, &endpoint).await?;
    let Some(action) = query.command(&page) else {
        return query.finish(page, None);
    };
    // Never retry a focus or element request. The Browser compares the
    // document and request IDs at the point of use, even after navigation.
    let bytes = rpc(&endpoint, &action, || query.timely()).await?;
    if !query.unchanged(&page, &current(query, &host, &endpoint).await?) {
        return None;
    }
    let query = query.clone();
    tokio::task::spawn_blocking(move || query.finish(page, Some(&bytes)))
        .await
        .ok()?
}

#[cfg(test)]
mod tests;
