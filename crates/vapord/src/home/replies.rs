// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] A person asks for a page or one exact exchange.
//! Keep words out of the feed, logs, background jobs, and read receipts.

#[cfg(test)]
mod tests;

use super::{DaemonState, HomeReply, No, Refusal, Reply, recent, sessions};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tokio::sync::Semaphore;
use vapor_proto::home::{
    SessionState,
    replies::{Action, Item, Key, Page},
};
use vapor_proto::{NATIVE_SESSION_FACET, ProviderKind, TaskRecord, missions};
use vapor_providers::recent::replies::{self as records, screen};
use vapor_store::VaporStore;

const SESSIONS: usize = 32;
const PAGE: usize = 24;

fn changed() -> No {
    No::new(
        Refusal::Changed,
        "The reply changed or is unavailable. Refresh Replies.",
    )
}

fn unavailable() -> No {
    No::new(Refusal::Failed, "Vapor couldn't load Replies. Try again.")
}

pub(super) async fn act(state: &DaemonState, action: Action) -> Reply {
    // Keep bursty refreshes out of the runtime and bound concurrent reads
    // even when a requester disconnects during a scan.
    static SLOTS: Semaphore = Semaphore::const_new(2);
    let slot = SLOTS.acquire().await.map_err(|_| unavailable())?;
    let state = state.clone();
    crate::blocking::run(move || {
        let _slot = slot;
        perform(&state, action)
    })
    .await
    .map_err(|_| unavailable())?
}

fn valid(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn perform(state: &DaemonState, action: Action) -> Reply {
    let store = state.vapor_store().map_err(|_| unavailable())?;
    let key = match &action {
        Action::List { after } => {
            if after.as_deref().is_some_and(|id| !valid(id)) {
                return Err(changed());
            }
            return list(state, &store, after.as_deref());
        }
        Action::Open { key } | Action::Mark { key, .. } => key,
    };
    if !valid(&key.id) {
        return Err(changed());
    }
    let source = sources(state)
        .ok_or_else(unavailable)?
        .into_iter()
        .take(SESSIONS)
        .find(|source| source.session == key.session)
        .ok_or_else(changed)?;
    let mut rows = Vec::new();
    source
        .read(state, &mut records::reader(), Some(key), &mut rows)
        .ok_or_else(changed)?;
    let mut row = rows.pop().ok_or_else(changed)?;
    if let Action::Mark { revision, read, .. } = action {
        let mark = store
            .mark_reply(row.id, revision, read)
            .map_err(|_| {
                No::new(
                    Refusal::Failed,
                    "Vapor couldn't save the read mark. Try again.",
                )
            })?
            .ok_or_else(changed)?;
        return Ok(HomeReply::Marked {
            revision: mark.revision(),
            read: mark.read(),
        });
    }
    marks(&store, std::slice::from_mut(&mut row))?;
    Ok(HomeReply::Reply {
        item: Box::new(row.item),
    })
}

struct Source {
    session: String,
    provider: ProviderKind,
    native: String,
}

impl Source {
    fn native<'a>(state: &DaemonState, task: &'a TaskRecord) -> Option<&'a str> {
        if !sessions::is_here(state, task)
            || task.uses_connection()
            || task.facets.contains_key(missions::FACET)
        {
            return None;
        }
        let native = task.facets.get(NATIVE_SESSION_FACET)?;
        let id = native["id"].as_str()?;
        (native["provider"] == task.provider.as_str() && !id.is_empty()).then_some(id)
    }

    /// Forgetting even one turn excludes a source when the native record
    /// cannot prove a one-to-one mapping to the retained history.
    fn permitted(&self, state: &DaemonState) -> bool {
        let Some(sid) = crate::trail::trail_session_id(self.provider.as_str(), &self.native) else {
            // OpenCode uses a separate native record. Grok UUIDs, like
            // other subscription conversations, have a Trail source.
            return vapor_providers::opencode::session_id(&self.native);
        };
        state.database_path().is_some_and(|db| {
            let path = vapor_search::history::path(&db);
            crate::prompt_history::permitted_on_disk(&path, &state.host_id().0, &sid) == Ok(true)
        })
    }

    fn read(
        &self,
        state: &DaemonState,
        files: &mut records::Reader,
        selected: Option<&Key>,
        out: &mut Vec<Row>,
    ) -> Option<bool> {
        if !self.permitted(state) {
            return None;
        }
        let history = recent::replies(state, &self.session, self.provider, &self.native, files)?;
        if !self.permitted(state) {
            return None;
        }
        let (title, project) = state.with_approval_task(&self.session, |task| {
            (task.provider == self.provider
                && Self::native(state, task) == Some(self.native.as_str()))
            .then(|| (sessions::title(state, task), task.project.clone()))
        })??;
        let title = screen(&title, 160);
        let project = screen(&project, 120);
        // A resumed conversation gets a new Home session key, but retains
        // marks for the same native exchanges in the same profile.
        let source = Sha256::new().chain_update(self.native.as_bytes());
        for reply in history.rows {
            let id = source.clone().chain_update(reply.id).finalize();
            let encoded = format!("{id:x}");
            if selected.is_some_and(|key| key.id != encoded) {
                continue;
            }
            let key = Key {
                session: self.session.clone(),
                id: encoded,
            };
            let text = |text: String, limit| {
                if selected.is_some() {
                    text
                } else {
                    screen(&text, limit)
                }
            };
            let item = Item {
                key,
                at: reply.at_ms / 1000,
                title: title.clone(),
                project: project.clone(),
                prompt: text(reply.prompt, 180),
                answer: text(reply.answer, 320),
                read: false,
                revision: 0,
            };
            out.push(Row {
                item,
                id: id.into(),
                at_ms: reply.at_ms,
                position: reply.position,
            });
        }
        Some(history.partial)
    }
}

struct Row {
    item: Item,
    id: [u8; 32],
    at_ms: u64,
    position: u64,
}

fn marks(store: &VaporStore, rows: &mut [Row]) -> Result<(), No> {
    let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
    let marks = store.reply_marks(&ids).map_err(|_| unavailable())?;
    for (row, mark) in rows.iter_mut().zip(marks) {
        row.item.read = mark.read();
        row.item.revision = mark.revision();
    }
    Ok(())
}

/// A resumed conversation may have several task records. Prefer the open
/// one, then the most recently updated. Leave the task lock before any I/O.
fn sources(state: &DaemonState) -> Option<Vec<Source>> {
    state.with_tasks(|tasks| {
        let mut chosen = HashMap::new();
        for task in tasks.records() {
            let Some(native) = Source::native(state, task) else {
                continue;
            };
            let rank = (
                sessions::state_of(task) != SessionState::Closed,
                task.updated_at_secs,
                task.id.as_str(),
            );
            let key = (task.provider, native);
            chosen
                .entry(key)
                .and_modify(|best| *best = std::cmp::max(*best, rank))
                .or_insert(rank);
        }
        let mut recent: Vec<_> = chosen.into_iter().collect();
        recent.sort_unstable_by(|(_, a), (_, b)| (b.1, b.2).cmp(&(a.1, a.2)));
        recent
            .into_iter()
            .take(SESSIONS + 1)
            .map(|((provider, native), (_, _, session))| Source {
                session: session.to_owned(),
                native: native.to_owned(),
                provider,
            })
            .collect()
    })
}

fn list(state: &DaemonState, store: &VaporStore, after: Option<&str>) -> Reply {
    let sources = sources(state).ok_or_else(unavailable)?;
    let mut partial = sources.len() > SESSIONS;
    let mut files = records::reader();
    let mut rows = Vec::new();
    for source in sources.into_iter().take(SESSIONS) {
        partial |= source
            .read(state, &mut files, None, &mut rows)
            .unwrap_or(true);
    }
    rows.sort_unstable_by_key(|r| std::cmp::Reverse((r.at_ms, r.position, r.id)));
    // The cursor is an opaque row identity, never an offset. An insertion
    // ahead of it cannot duplicate a row. Expired cursors require refresh.
    if let Some(after) = after {
        let index = rows
            .iter()
            .position(|r| r.item.key.id == after)
            .ok_or_else(changed)?;
        rows.drain(..=index);
    }
    let more = rows.len() > PAGE;
    rows.truncate(PAGE);
    marks(store, &mut rows)?;
    let next = rows.last().filter(|_| more).map(|r| r.item.key.id.clone());
    let rows = rows.into_iter().map(|r| r.item).collect();
    Ok(HomeReply::Replies {
        page: Box::new(Page {
            rows,
            next,
            partial,
        }),
    })
}
