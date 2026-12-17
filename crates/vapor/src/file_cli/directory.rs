// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local person, one selected working directory, one live process.
//! The JSON viewer and the terminal share the same admission and read path.

#[cfg(test)]
mod tests;
mod visit;
mod wire;

use crate::client::{VaporClient, local_history_home, local_token_path};
use std::{
    io::{self, IsTerminal, Read},
    path::PathBuf,
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::oneshot,
    time::{Instant, timeout_at},
};
use vapor_files::preview::DIRECTORY_FEATURE;
use vapor_os::import_file::directory::{Entry, SUPPORTED};
use vapor_tui::directory::{Content, Request, Response};
use visit::Visit;

const HOST_ASSERTION: &str = "VAPOR_DIRECTORY_HOST_ID";
const WAIT: Duration = Duration::from_secs(5);
const LIFETIME: Duration = Duration::from_secs(30 * 60);
const MAX_REQUESTS: usize = 4096;

fn person_home() -> Option<PathBuf> {
    if !SUPPORTED
        || std::env::var_os("VAPOR_HOST_ID").is_some()
        || std::env::var_os(crate::swap::SESSION_LINES_ENV).is_some()
    {
        return None;
    }
    local_history_home("Folder previews")
        .ok()
        .filter(|p| p.is_absolute())
}

fn receipt(host: &str, status: u16, bytes: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Receipt {
        host: String,
        feature: String,
    }
    status == 200
        && bytes.len() <= 1024
        && bytes.first() == Some(&b'{')
        && serde_json::from_slice::<Receipt>(bytes)
            .is_ok_and(|r| r.host == host && r.feature == DIRECTORY_FEATURE)
}

async fn authority(expected: Option<&str>) -> Option<String> {
    let home = person_home()?;
    let host = vapor_providers::host_identity::load_host_id(&home)?.0;
    if host.is_empty()
        || expected.is_some_and(|h| h != host)
        || std::env::var_os(HOST_ASSERTION).is_some_and(|h| h.to_str() != Some(host.as_str()))
    {
        return None;
    }
    let path = local_token_path(&home);
    let file =
        vapor_os::private_file::open_regular_below(&home, path.strip_prefix(&home).ok()?).ok()?;
    if !vapor_os::private_file::owned_private_regular(&file).ok()? {
        return None;
    }
    let mut token = zeroize::Zeroizing::new(String::new());
    file.take(4097).read_to_string(&mut token).ok()?;
    if token.len() > 4096 || token.trim().is_empty() {
        return None;
    }
    #[cfg(not(test))]
    let endpoint = crate::client::DEFAULT_DAEMON_URL;
    #[cfg(test)]
    let endpoint = &tests::endpoint()?;
    let client = VaporClient::new(endpoint, None).ok()?;
    let (status, bytes) = client
        .v2_send(
            "GET",
            "/v2/files/preview/visit",
            None,
            Some(token.trim()),
            Duration::from_secs(2),
        )
        .await
        .ok()?;
    receipt(&host, status, &bytes).then_some(host)
}

// Use a detached thread with no output authority. A stuck filesystem call
// must neither pin Tokio's shutdown nor write a late result after expiry.
async fn bounded<T: Send + 'static>(
    until: Instant,
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("folder-visit".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .ok()?;
    let reply = timeout_at(until, rx).await.ok()?.ok()??;
    (Instant::now() < until).then_some(reply)
}

struct Session {
    host: String,
    visit: Visit,
}

async fn perform<T: Send + 'static>(
    session: &mut Option<Session>,
    target: Option<String>,
    until: Instant,
    apply: impl FnOnce(&mut Visit) -> Option<T> + Send + 'static,
) -> Option<T> {
    if target.is_none() != session.is_none() || Instant::now() >= until {
        return None;
    }
    let previous = session.take();
    let runtime = Handle::current();
    let (current, result) = bounded(until, move || {
        let expected = previous.as_ref().map(|s| s.host.as_str());
        let host = runtime.block_on(authority(expected))?;
        let mut current = match previous {
            Some(s) => s,
            None => Session {
                host,
                visit: Visit::open(Entry::current().ok()?)?,
            },
        };
        current.visit.selected()?;
        let result = apply(&mut current.visit)?;
        runtime.block_on(authority(Some(&current.host)))?;
        current.visit.selected()?;
        current
            .visit
            .check(target.as_deref().unwrap_or(&current.visit.root))?;
        Some((current, result))
    })
    .await?;
    *session = Some(current);
    Some(result)
}

pub(super) async fn serve() -> Result<i32, String> {
    wire::serve()
        .await
        .map_err(|_| "Cannot read or write the folder visit.".into())
}

fn render(visit: &mut Visit, request: Request) -> Option<Response> {
    match request {
        Request::Open => visit.list(&visit.root.clone(), None).map(Response::Page),
        Request::List { handle, after } => {
            visit.list(&handle, after.as_deref()).map(Response::Page)
        }
        Request::Check(handle) => visit.check(&handle).map(|_| Response::Current(handle)),
        Request::Preview(handle) => {
            let (mime, bytes) = visit.read(&handle)?;
            Some(Response::Preview {
                handle,
                content: Content::decode(mime, &bytes)?,
            })
        }
    }
}

pub(crate) async fn terminal() -> Result<i32, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || person_home().is_none() {
        return Err("Open this folder in a local personal terminal.".into());
    }
    let _release = crate::update_cli::hold_release();
    let (send, mut requests) = tokio::sync::mpsc::channel::<Request>(2);
    let (answers, receive) = std::sync::mpsc::sync_channel(2);
    let service = tokio::spawn(async move {
        let expires = Instant::now() + LIFETIME;
        let mut session = None;
        for _ in 0..MAX_REQUESTS {
            let Ok(Some(request)) = timeout_at(expires, requests.recv()).await else {
                break;
            };
            let until = (Instant::now() + WAIT).min(expires);
            let target = match &request {
                Request::Open => None,
                Request::List { handle, .. }
                | Request::Preview(handle)
                | Request::Check(handle) => Some(handle.clone()),
            };
            let Some(response) =
                perform(&mut session, target, until, move |v| render(v, request)).await
            else {
                break;
            };
            if answers.try_send(response).is_err() {
                break;
            }
        }
    });
    let result = tokio::task::spawn_blocking(move || {
        vapor_tui::directory::run(move |query| send.try_send(query).is_ok(), receive)
    })
    .await;
    service.abort();
    let _ = service.await;
    result
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| "Cannot display the selected folder.".into())
}
