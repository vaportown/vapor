// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Who sent a request: the person, a session's wrapper, or a program that runs in a session.
//! Private reads, answers in Needs you, and session starts rely on it. The daemon knows it
//! from the wrappers that registered here and from the process behind the connection.
//! `checked_name_text` passes its text through until its callers let go of it.

use std::collections::HashMap;
use std::io;

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use vapor_proto::{HostId, SessionId};
use vapor_store::locks::{Mutex, MutexGuard};

use crate::events_v2::{Guard, HostRule};
use crate::http::Peer;
use crate::state::DaemonState;
use crate::tokens::Writer;

/// The process of each session's wrapper, with the moment it began. A session's record can
/// end, go, or change its session while that process runs on, so a wrapper is known here from
/// its registration until its process ends.
#[derive(Debug, Default)]
pub(crate) struct Wrappers(Mutex<HashMap<String, (u32, String)>>);

impl Wrappers {
    /// A disk check must account for a wrapper whose task has ended. Leave
    /// registrations alone and check process lifetimes outside the lock.
    pub(crate) fn live_ids(&self) -> Option<std::collections::HashSet<String>> {
        let mut known = self.0.lock().ok()?.clone();
        known.retain(|_, (pid, birth)| runs(*pid, birth));
        Some(known.into_keys().collect())
    }

    /// The wrappers that run. One that ended is forgotten, because its number can belong to
    /// another program by now.
    fn running(&self) -> MutexGuard<'_, HashMap<String, (u32, String)>> {
        let mut known = self.0.lock().unwrap_or_else(|e| e.into_inner());
        known.retain(|_, (pid, birth)| runs(*pid, birth));
        known
    }
}

/// Whether the process `pid` that began at `birth` runs. When either beginning can't be read,
/// any process with this number counts.
fn runs(pid: u32, birth: &str) -> bool {
    match vapor_os::peer::process_birth(pid) {
        Some(now) if !birth.is_empty() => now == birth,
        _ => vapor_os::process::is_alive(pid) != Some(false),
    }
}

impl DaemonState {
    pub(crate) async fn checked_name_text(&self, text: String) -> io::Result<String> {
        Ok(text)
    }

    /// Knows the wrapper that registers a session, off the async thread.
    pub(crate) async fn register_wrapper(
        &self,
        session: &SessionId,
        host: Option<&HostId>,
        pid: u32,
    ) -> io::Result<()> {
        let pid = (host == Some(self.host_id())).then_some(pid);
        let (state, session) = (self.clone(), session.clone());
        crate::blocking::run(move || state.note_wrapper(&session, pid))
            .await
            .map_err(io::Error::other)?
    }

    /// Knows the process `pid` as the wrapper of `session` until it ends. While it runs, no
    /// other process registers that session. `pid` is `None` for a wrapper on another host.
    fn note_wrapper(&self, session: &SessionId, pid: Option<u32>) -> io::Result<()> {
        let mut known = self.wrappers().running();
        if let Some((wrapper, _)) = known.get(&session.0) {
            return if pid == Some(*wrapper) {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "This session's wrapper runs, and only that wrapper can register it.",
                ))
            };
        }
        let Some(pid) = pid.filter(|pid| vapor_os::process::is_alive(*pid) != Some(false)) else {
            return Ok(());
        };
        let birth = vapor_os::peer::process_birth(pid).unwrap_or_default();
        known.insert(session.0.clone(), (pid, birth.clone()));
        drop(known);
        let kept = self.vapor_store().and_then(|db| {
            db.remember_wrapper(&session.0, pid, &birth)
                .map_err(io::Error::other)
        });
        if let Err(err) = kept {
            eprintln!("vapord: a restart will not know the wrapper of a session: {err}");
        }
        Ok(())
    }

    /// Reads back which wrappers still run, once when the daemon starts. A database from
    /// before 0.8 has only the sessions' records to tell.
    pub fn recall_wrappers(&self) -> io::Result<()> {
        let (kept, ended) = self
            .vapor_store()?
            .prune_wrappers(runs)
            .map_err(io::Error::other)?;
        let ended: std::collections::HashSet<(String, u32)> = ended.into_iter().collect();
        self.wrappers().running().extend(
            kept.into_iter()
                .map(|(session, pid, birth)| (session, (pid, birth))),
        );
        for task in self.watched_tasks()? {
            if let Some(session) = &task.session_id {
                // Skip sessions whose stored wrapper was already proved dead or
                // PID-recycled; the watched-task fallback is only for pre-0.8 stores.
                if task
                    .pid
                    .is_some_and(|pid| ended.contains(&(session.0.clone(), pid)))
                {
                    continue;
                }
                // Refused when the session is known already.
                let _ = self.note_wrapper(session, task.pid);
            }
        }
        Ok(())
    }
}

/// A refused request: its status and message.
pub(crate) struct Refused(StatusCode, String);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<Refused> for (StatusCode, String) {
    fn from(refused: Refused) -> Self {
        (refused.0, refused.1)
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Refused {
    Refused(status, message.into())
}

/// The host that a registration comes from. A wrapper registers itself, so the process that it
/// names is the one that sends the request. Once that process has ended, a program inside
/// another session can't take its session over.
pub(crate) fn registering_host(
    state: &DaemonState,
    rule: HostRule,
    peer: Option<Peer>,
    (session, pid): (&SessionId, u32),
    named: Option<HostId>,
) -> Result<Option<HostId>, Refused> {
    let here = Some(state.host_id().clone());
    match peer {
        Some(peer) if peer.is(pid) => {
            let known = state.task_id_for_session(&session.0).is_some();
            if known && wrapper(state, &session.0).is_none() {
                not_from_a_session(state, Some(Peer::Process(pid)))?;
            }
            Ok(here)
        }
        // A request handed to the router in-process has no connection to look at.
        None if rule != HostRule::Remote => Ok(named),
        _ if named == here => Err(refuse(
            StatusCode::FORBIDDEN,
            "Only the wrapper itself can register its session, on its own host.",
        )),
        _ => Ok(named),
    }
}

/// Whether the wrapper of any session sent a request.
pub(crate) fn from_a_wrapper(state: &DaemonState, peer: Option<Peer>) -> bool {
    peer.is_none_or(|peer| state.wrappers().running().values().any(|w| peer.is(w.0)))
}

/// Refuses a request whose sending process belongs to a running session. This attributes a
/// request to a session; it does not prove the person sent it.
pub(crate) fn not_from_a_session(state: &DaemonState, peer: Option<Peer>) -> Result<(), Refused> {
    let why = "only the person at this computer can do this, not from inside a session";
    outside_sessions(state, peer, why)
}

/// [`not_from_a_session`], and `why` tells a program in a session what it may do.
pub(crate) fn outside_sessions(
    state: &DaemonState,
    peer: Option<Peer>,
    why: &str,
) -> Result<(), Refused> {
    outside_other_sessions(state, peer, None, why)
}

/// A nested wrapper must not hide that its caller also belongs to another session.
pub(crate) fn outside_other_sessions(
    state: &DaemonState,
    peer: Option<Peer>,
    except: Option<&str>,
    why: &str,
) -> Result<(), Refused> {
    // A request handed to the router in-process has no connection to look at.
    let Some(peer) = peer else { return Ok(()) };
    let wrappers: Vec<u32> = state
        .wrappers()
        .running()
        .iter()
        .filter(|(name, _)| Some(name.as_str()) != except)
        .map(|(_, w)| w.0)
        .collect();
    if wrappers.is_empty() {
        return Ok(());
    }
    let look = || match peer {
        Peer::Process(pid) => vapor_os::peer::belongs_to(pid, &wrappers),
        Peer::Tcp { server, client } => {
            vapor_os::peer::client_belongs_to(server, client, &wrappers)
        }
        Peer::Unknown => None,
    };
    // Programs start and end meanwhile, so one look can miss the sender or one above it. Look
    // again before refusing what the person may have sent.
    match look().or_else(look) {
        Some(false) => Ok(()),
        Some(true) => Err(refuse(StatusCode::FORBIDDEN, why)),
        // For example a script whose terminal has closed.
        None => Err(refuse(
            StatusCode::FORBIDDEN,
            "the daemon could not tell whether a session sent this request; send it from an open \
             terminal on this computer, outside every session",
        )),
    }
}

/// The process of a session's wrapper, while it runs. `session` is the ID of its record or of
/// its wrapper.
pub(crate) fn wrapper(state: &DaemonState, session: &str) -> Option<u32> {
    let named = state.with_approval_task(session, |record| record.session_id.clone());
    let wrapper = named
        .flatten()
        .map_or_else(|| session.to_owned(), |id| id.0);
    Some(state.wrappers().running().get(&wrapper)?.0)
}

/// Whether a session's own wrapper sent a request.
pub(crate) fn from_wrapper(state: &DaemonState, peer: Option<Peer>, session: &str) -> bool {
    peer.is_none_or(|peer| wrapper(state, session).is_some_and(|wrapper| peer.is(wrapper)))
}

/// Refuses a request that no program of this session sent: neither its wrapper nor anything
/// that belongs to it.
pub(crate) fn from_session(
    state: &DaemonState,
    peer: Option<Peer>,
    session: &str,
) -> Result<(), Refused> {
    // A request handed to the router in-process has no connection to look at.
    let Some(peer) = peer else { return Ok(()) };
    let look = || {
        wrapper(state, session).is_some_and(|wrapper| match peer {
            Peer::Process(pid) => vapor_os::peer::belongs_to(pid, &[wrapper]) == Some(true),
            Peer::Tcp { server, client } => vapor_os::peer::held_under(wrapper, client, server),
            Peer::Unknown => false,
        })
    };
    // Programs start and end meanwhile, so one look can miss the sender.
    if look() || look() {
        return Ok(());
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        "only a program that runs in this session can do this",
    ))
}

/// Refuses a request about what belongs to `session`, such as its inbox, unless that session
/// or the person sends it. A wrapper sends no token here, so its process counts.
pub(crate) fn from_itself_or_the_person(
    state: &DaemonState,
    guard: &Guard,
    headers: &HeaderMap,
    peer: Option<Peer>,
    session: &str,
) -> Result<(), Refused> {
    let writer = guard.authenticated_writer(headers, peer).ok();
    let own = match &writer {
        Some(Writer::Wrapper { session: by } | Writer::Session { session: by }) => by == session,
        _ => from_wrapper(state, peer, session),
    };
    if own {
        return Ok(());
    }
    if writer == Some(Writer::Person) {
        return not_from_a_session(state, peer.map(|peer| peer.named_by(headers)));
    }
    Err(refuse(
        StatusCode::FORBIDDEN,
        "only the session itself and the person at this computer can do this",
    ))
}

#[cfg(test)]
mod tests;
