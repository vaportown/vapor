// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Validate each source separately before giving its chapters a position.
//! The same turn number may appear on either side of a switch.

use super::{Chapter, ChapterQuery, History, TurnSummary};
use serde::Deserialize;
use serde_json::Value;
use vapor_proto::chapters::{
    MAX_EARLIER_BYTES, MAX_EARLIER_CHAPTERS, MAX_EARLIER_SOURCES, valid_trail_id,
};

#[derive(Clone, PartialEq)]
pub(super) struct Prior {
    pub(super) trail: String,
    pub(super) provider: vapor_proto::ProviderKind,
    pub(super) source: String,
    pub(super) latest: Option<TurnSummary>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    trail_session_id: String,
    source: String,
    chapters: Vec<Chapter>,
    latest_turn: Option<TurnSummary>,
}

impl History {
    pub(super) fn join(&mut self, query: &ChapterQuery, earlier: Option<Value>) -> Option<()> {
        let mut current = query.clone();
        if query.earlier.is_some() {
            current.expand = None;
        }
        if !self.accepts(&current)
            || query
                .timeline
                .as_ref()
                .is_some_and(|sid| *sid != self.trail_session_id)
        {
            return None;
        }
        let Some(earlier) = earlier else {
            // A host without the optional feature returns only the active trail.
            return query.earlier.is_none().then_some(());
        };
        query.timeline.as_ref()?;
        if earlier.as_array()?.len() > MAX_EARLIER_SOURCES
            || serde_json::to_vec(&earlier).ok()?.len() > MAX_EARLIER_BYTES
        {
            return None;
        }
        let pages: Vec<Page> = serde_json::from_value(earlier).ok()?;
        let mut seen = vec![self.trail_session_id.clone()];
        let mut chapters = Vec::new();
        for page in pages {
            let sid = page.trail_session_id;
            if !valid_trail_id(&sid)
                || seen.contains(&sid)
                || page.chapters.is_empty()
                || chapters.len() + page.chapters.len() > MAX_EARLIER_CHAPTERS
            {
                return None;
            }
            let provider = serde_json::from_value(sid.split_once(':')?.0.into()).ok()?;
            let mut selected = query.clone();
            if selected.earlier.as_ref() != Some(&sid) {
                selected.expand = None;
            }
            let previous = Self {
                state: self.state.clone(),
                host_id: self.host_id.clone(),
                task_id: self.task_id.clone(),
                session_id: self.session_id.clone(),
                trail_session_id: sid.clone(),
                source: page.source,
                chapters: page.chapters,
                latest_turn: page.latest_turn,
            };
            if !previous.accepts(&selected) {
                return None;
            }
            let count = previous.chapters.len();
            for (i, mut chapter) in previous.chapters.into_iter().enumerate() {
                chapter.prior = Some(Prior {
                    trail: sid.clone(),
                    provider,
                    source: previous.source.clone(),
                    latest: if i + 1 == count {
                        previous.latest_turn.clone()
                    } else {
                        None
                    },
                });
                chapters.push(chapter);
            }
            seen.push(sid);
        }
        if query
            .earlier
            .as_ref()
            .is_some_and(|sid| !seen[1..].contains(sid))
        {
            return None;
        }
        chapters.append(&mut self.chapters);
        self.chapters = chapters;
        Some(())
    }

    pub(super) fn has_earlier(&self) -> bool {
        self.chapters.first().is_some_and(|c| c.prior.is_some())
    }

    pub(super) fn same_prior_chapters(&self, other: &Self) -> bool {
        let earlier = |chapter: &&Chapter| chapter.prior.is_some();
        self.chapters
            .iter()
            .take_while(earlier)
            .eq(other.chapters.iter().take_while(earlier))
    }
}
