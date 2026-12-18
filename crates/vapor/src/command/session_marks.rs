// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The default local person's terminal is the only client that reads this
//! file. The daemon confirms a stop or close, independently of the local mark.

use crate::client::{
    DEFAULT_DAEMON_URL, VaporClient, encode_path_segment, local_history_home, local_token_path,
    read_token,
};
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::oneshot};
use vapor_tui::{
    TuiState,
    app::marks::{Change, Marks, Request},
};

const WAIT: Duration = Duration::from_secs(8);
const MAX: u64 = 1024 * 1024;
const FILE: &str = "terminal-v1.json";

#[cfg(test)]
mod tests;

fn read(dir: &Path) -> io::Result<Marks> {
    // Merely opening the grid shouldn't create a data directory.
    if !dir.try_exists()? {
        return Ok(Marks::default());
    }
    let Some(f) = vapor_os::private_file::open_app_record(&dir.join(FILE), false)? else {
        return Ok(Marks::default());
    };

    let mut bytes = Vec::new();
    f.take(MAX + 1).read_to_end(&mut bytes)?;
    let marks: Marks = serde_json::from_slice(&bytes)?;
    if bytes.len() as u64 > MAX || !marks.valid() || serde_json::to_vec(&marks)? != bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(marks)
}

struct TerminalLock(File);

impl Drop for TerminalLock {
    fn drop(&mut self) {
        // On Unix, a child between fork and exec can keep our file
        // description alive. End the lock when the write finishes.
        let _ = self.0.unlock();
    }
}

fn locked(dir: &Path) -> io::Result<TerminalLock> {
    let file = vapor_os::private_file::open_app_record(&dir.join("terminal.lock"), true)?
        .ok_or(io::ErrorKind::NotFound)?;
    file.try_lock()?;
    Ok(TerminalLock(file))
}

fn write(dir: &Path, request: &Request) -> io::Result<Marks> {
    let _guard = locked(dir)?;
    let mut marks = read(dir)?;
    if !marks.apply(request) || !marks.valid() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut pending, &marks)?;
    pending.flush()?;
    pending.as_file().sync_all()?;
    pending.persist(dir.join(FILE)).map_err(|e| e.error)?;
    Ok(marks)
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Working,
    StopRequested,
    Closed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt<'a> {
    // A derived enum also accepts an object such as {"closed": null}.
    // Only the single string field sent by this host can confirm a close.
    outcome: &'a str,
}

fn decode(data: &[u8]) -> Option<Outcome> {
    if data.len() > 128 || data.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    match serde_json::from_slice::<Receipt>(data).ok()?.outcome {
        "working" => Some(Outcome::Working),
        "stop_requested" => Some(Outcome::StopRequested),
        "closed" => Some(Outcome::Closed),
        _ => None,
    }
}

fn selection(request: &Request, host: &str) -> Option<(String, Vec<u8>)> {
    let task = &request.task;
    if host.is_empty()
        || task.host_id.as_ref().is_some_and(|h| h.0 != host)
        || task.id.is_empty()
        || task.id.len() > 256
        || matches!(task.id.as_str(), "." | "..")
        || task.id.starts_with("mission-")
        || !task
            .id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_:.~".contains(&c))
    {
        return None;
    }
    let action = match request.change {
        Change::Archive => "archive",
        Change::Stop => "stop",
        _ => return None,
    };
    let body = serde_json::json!({
        "action":action, "host_id":host, "session_id":task.session_id, "pid":task.pid,
        "created_at_secs":task.created_at_secs, "updated_at_secs":task.updated_at_secs,
        "rex_session":task.rex_session, "rex_window":task.rex_window, "rex_block":task.rex_block
    });
    Some((
        format!("/v1/tasks/{}/archive", encode_path_segment(&task.id)),
        serde_json::to_vec(&body).ok()?,
    ))
}

fn personal() -> Option<PathBuf> {
    if !super::personal_workspace() || std::env::var_os(crate::swap::SESSION_LINES_ENV).is_some() {
        return None;
    }
    local_history_home("Session archive").ok()
}

async fn confirm(request: &Request) -> Option<Outcome> {
    let home = personal()?;
    let host = vapor_providers::host_identity::load_host_id(&home)?.0;
    let (path, body) = selection(request, &host)?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None).ok()?;
    if !client.endpoint().is_some_and(|ep| ep.is_local()) {
        return None;
    }
    let (200, data) = client
        .v2_get("/v2/meta", Duration::from_secs(3))
        .await
        .ok()?
    else {
        return None;
    };
    if data.len() > 256 * 1024 {
        return None;
    }
    let meta: vapor_events::Meta = serde_json::from_slice(&data).ok()?;
    if meta.host != host || !meta.has_feature("confirmed-session-archive") || personal()? != home {
        return None;
    }
    let token = read_token(&local_token_path(&home))?;
    // Send exactly once. A timeout, disconnect or unfamiliar receipt leaves the row visible.
    let (200, data) = client
        .v2_send("POST", &path, Some(&body), Some(&token), WAIT)
        .await
        .ok()?
    else {
        return None;
    };
    decode(&data)
}

enum Reply {
    Host(Option<Outcome>),
    Saved(Option<Marks>),
}

struct Pending {
    request: Arc<Request>,
    rx: oneshot::Receiver<Reply>,
}

#[derive(Default)]
pub(super) struct SessionMarks {
    dir: Option<PathBuf>,
    next: Option<Instant>,
    loading: Option<oneshot::Receiver<Option<Marks>>>,
    pending: Option<Pending>,
}

impl SessionMarks {
    pub(super) fn new(enabled: bool) -> Self {
        let dir = if enabled && personal().is_some() {
            vapor_os::paths::data_dir().map(|p| p.join("session-grid"))
        } else {
            None
        };
        Self {
            dir,
            ..Self::default()
        }
    }

    fn save(&mut self, request: Arc<Request>, handle: &Handle) {
        let (tx, rx) = oneshot::channel();
        self.pending = Some(Pending {
            request: request.clone(),
            rx,
        });
        let Some(path) = self.dir.clone() else { return };
        handle.spawn_blocking(move || {
            if !tx.is_closed() && personal().is_some() {
                let _ = tx.send(Reply::Saved(write(&path, &request).ok()));
            }
        });
    }

    pub(super) fn start(&mut self, request: Arc<Request>, state: &mut TuiState, handle: &Handle) {
        if self.pending.is_some() || self.dir.is_none() || !state.session_mark_current(&request) {
            state.finish_session_mark(&request, None, "Session changed. Select it again.");
            return;
        }
        self.loading = None;
        match request.change {
            Change::Pin | Change::Restore => self.save(request, handle),
            Change::Stop | Change::Archive => {
                let (mut tx, rx) = oneshot::channel();
                self.pending = Some(Pending {
                    request: request.clone(),
                    rx,
                });
                handle.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = tx.closed() => (),
                        reply = tokio::time::timeout(Duration::from_secs(12), confirm(&request)) => {
                            let _ = tx.send(Reply::Host(reply.ok().flatten()));
                        }
                    }
                });
            }
        }
    }

    pub(super) fn collect(&mut self, state: &mut TuiState, enabled: bool, handle: &Handle) -> bool {
        let Some(path) = &self.dir else { return false };
        if !enabled {
            self.loading = None;
            self.pending = None;
            self.next = None;
            state.set_session_marks(None);
            return false;
        }
        if let Some(pending) = self.pending.as_mut() {
            use oneshot::error::TryRecvError;
            let reply = match pending.rx.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Closed) => Reply::Host(None),
            };
            let request = pending.request.clone();
            self.pending = None;
            self.next = None;
            let mut saved = None;
            let message = match (request.change, reply) {
                (Change::Stop, Reply::Host(Some(Outcome::StopRequested))) => {
                    "Stop requested. Archive after it stops."
                }
                (Change::Archive, Reply::Host(Some(Outcome::Working))) => {
                    "Still working. Choose Archive to review Stop."
                }
                (Change::Archive, Reply::Host(Some(Outcome::Closed)))
                    if state.session_mark_after_close(&request) =>
                {
                    self.save(request, handle);
                    return false;
                }
                (_, Reply::Host(_)) => "Not confirmed. Check the session and its host.",
                (_, Reply::Saved(None)) => "Couldn’t save. Check the session and try again.",
                (change, Reply::Saved(value)) => {
                    saved = value;
                    match change {
                        Change::Archive => "Archived · a Archive",
                        Change::Restore => "Restored · a Sessions",
                        _ => "Session pin updated.",
                    }
                }
            };
            state.finish_session_mark(&request, saved, message);
            return matches!(request.change, Change::Stop | Change::Archive);
        }
        if let Some(rx) = &mut self.loading {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return false,
                Ok(value) => state.set_session_marks(value),
                Err(_) => state.set_session_marks(None),
            }
            self.loading = None;
        }
        // Reconcile independent windows without blocking the render loop.
        let now = Instant::now();
        if self.next.is_none_or(|next| now >= next) {
            self.next = Some(now + Duration::from_secs(5));
            let dir = path.clone();
            let (tx, rx) = oneshot::channel();
            self.loading = Some(rx);
            handle.spawn_blocking(move || {
                let _ = tx.send(read(&dir).ok());
            });
        }
        false
    }
}
