// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person must opt into new writing *before* launch or save. Keep the
//! eligible URLs in memory until confirmation. Never revisit stored prompts.
use crate::state::DaemonState;
use std::{collections::VecDeque, sync::Mutex};
use vapor_library::capture::{self, Decision, Selection, Source};
use vapor_store::{VaporStore, reading::Scope};

// spec[impl library.capture.persons-writing-only]
// A marker distinguishes the composer from unattended clients using the same
// dispatch endpoint. The handler separately authenticates the writer.
pub(crate) fn attributed(
    state: &DaemonState,
    host: Option<&vapor_proto::HostId>,
    query: Option<&str>,
    headers: &axum::http::HeaderMap,
) -> bool {
    let mut authors = query
        .unwrap_or_default()
        .split('&')
        .filter(|part| part.split('=').next() == Some("prompt_author"));
    host == Some(state.host_id())
        && !headers.contains_key("vapor-acting-session")
        && authors.next() == Some("prompt_author=person")
        && authors.next().is_none()
}

pub(crate) struct Pending {
    epoch: u64,
    selection: Selection,
}

pub(crate) async fn prompt(state: &DaemonState, text: &str, person: bool) -> Option<Pending> {
    if !person || !text.contains("://") {
        return None;
    }
    let db = state.vapor_store().ok()?;
    let host = state.host_id().0.clone();
    let text = text.to_owned();
    crate::blocking::run(move || Pending::prepare(&db, &host, &text, Source::SentByPerson))
        .await
        .ok()?
}

impl Pending {
    pub(crate) fn prepare(db: &VaporStore, host: &str, text: &str, source: Source) -> Option<Self> {
        let policy = db.reading_policy(host).ok()?;
        if !policy.writing {
            return None;
        }
        let selection = capture::select(text, source, true);
        (!selection.items.is_empty()).then_some(Self {
            epoch: policy.revision,
            selection,
        })
    }

    pub(crate) async fn confirm(self, state: &DaemonState, task: &vapor_proto::TaskRecord) {
        if !task.has_launch_evidence() || task.host_id.as_ref() != Some(state.host_id()) {
            return;
        }
        let Ok(db) = state.vapor_store() else { return };
        let scope = Scope {
            host: state.host_id().0.clone(),
            kind: "session".into(),
            id: task.id.clone(),
        };
        let owner = state.clone();
        let _ = crate::blocking::run(move || self.save(&db, &owner, scope)).await;
    }

    // spec[impl library.capture.prompt-links+2] spec[impl library.capture.per-writing-limit]
    pub(crate) fn save(self, db: &VaporStore, state: &DaemonState, scope: Scope) {
        // A storage failure cannot turn a successful send or note save into a retry.
        match self.selection.decision {
            Decision::Save => {
                let _ = db.reading_capture(
                    &scope,
                    &self.selection,
                    self.epoch,
                    DaemonState::now_secs(),
                );
            }
            Decision::Choose
                if db.reading_enabled(&scope.host).ok().flatten() == Some(self.epoch) =>
            {
                state.writing_choices().offer(scope, self)
            }
            _ => {}
        }
    }
}

// Unlike replies, a launch has no live wrapper at confirmation. Bound the
// temporary choices and never write an unselected batch into the library.
#[derive(Default)]
pub(crate) struct Choices(Mutex<VecDeque<(Scope, Pending)>>);

impl Choices {
    fn offer(&self, scope: Scope, pending: Pending) {
        if let Ok(mut batches) = self.0.lock() {
            batches
                .retain(|(s, p)| *s != scope && (s.host != scope.host || p.epoch == pending.epoch));
            batches.truncate(15);
            batches.push_front((scope, pending));
        }
    }

    pub(crate) fn urls(&self, scope: &Scope, epoch: u64) -> Vec<String> {
        let Ok(batches) = self.0.lock() else {
            return vec![];
        };
        batches
            .iter()
            .filter(|(s, p)| *s == *scope && p.epoch == epoch)
            .flat_map(|(_, p)| {
                p.selection
                    .items
                    .iter()
                    .map(|v| v.canonical_url().as_str().to_owned())
            })
            .collect()
    }
}
