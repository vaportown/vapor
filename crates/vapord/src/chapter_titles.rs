// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A pane uses the same local chapter as the reader. Never ask a model,
//! expand a turn, or put generated text in the public task or a plugin event.

use super::{ChapterQuery, DaemonState, SearchIndex, View, history, track, verified};
use futures_util::{StreamExt, stream};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};
use vapor_proto::rex_grid::Cell;
use vapor_store::ChapterBinding;

#[derive(Clone, PartialEq, Eq)]
struct Source {
    selection: (ChapterBinding, String),
    revision: u64,
}

struct Title {
    source: Source,
    checked: Instant,
    text: Option<String>,
}

#[derive(Default)]
pub(crate) struct PaneTitles(HashMap<Cell, Title>);

/// The host index is the authority for retention, including a forgotten
/// conversation. Fetch only revision numbers on an unchanged desktop.
async fn sources(
    state: &DaemonState,
    path: &Path,
    cells: Vec<(Cell, ChapterBinding)>,
) -> HashMap<Cell, Source> {
    let path = path.to_owned();
    let state = state.clone();
    crate::blocking::run(move || {
        let host = &state.host_id().0;
        let mut sources = HashMap::new();
        if !path.is_file() {
            return sources;
        }
        let (Ok(store), Ok(index)) = (state.vapor_store(), SearchIndex::open_history(&path, false))
        else {
            return sources;
        };
        let home = state.effective_home_dir();
        for (cell, active) in cells {
            let Ok(Some(row)) = store.task_chapter_binding(host, &cell.task_id) else {
                continue;
            };
            if row != active || row.wrapper.as_deref() != Some(cell.session_id.as_str()) {
                continue;
            }
            let Some(sid) = track(&home, &row) else {
                continue;
            };
            let Ok(Some(revision)) = index.digest_tip(host, &sid) else {
                continue;
            };
            sources.insert(
                cell,
                Source {
                    selection: (row, sid),
                    revision,
                },
            );
        }
        sources
    })
    .await
    .unwrap_or_default()
}

// spec[impl session.title.generated+2] spec[impl session.title.not-redundant]
async fn read(state: &DaemonState, path: &Path, cell: &Cell, source: &Source) -> Option<Title> {
    let query = ChapterQuery {
        host_id: state.host_id().0.clone(),
        task_id: cell.task_id.clone(),
        session_id: Some(cell.session_id.clone()),
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    let (reader, receipt) = verified(
        state,
        &query,
        &source.selection,
        path.into(),
        View::Compact {
            reply_excerpt: false,
        },
    )
    .await
    .ok()?;
    if receipt.exclusions
        || receipt.last_revision != source.revision
        || !receipt.preview_current(state)
    {
        return None;
    }
    Some(Title {
        source: source.clone(),
        checked: Instant::now(),
        text: chapter_title(reader),
    })
}

fn chapter_title(mut reader: super::Reader) -> Option<String> {
    let chapter = reader.chapters.pop()?;
    if reader.source != "supplied_digests" || reader.latest_turn?.turn != chapter.last_turn {
        return None;
    }
    let title = chapter.title?;
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty() && line.chars().count() <= 96 && !line.contains(char::is_control))
        .then_some(line)
}

impl PaneTitles {
    // Never reserve all reader slots or keep a slow pane on the critical
    // path for registration. A missing answer leaves the checked fallback.
    pub(crate) async fn refresh(
        &mut self,
        state: &DaemonState,
        cells: Vec<(Cell, ChapterBinding)>,
    ) {
        let Some(path) = state
            .database_path()
            .map(|p| history::path(&p))
            .filter(|_| !cells.is_empty())
        else {
            self.0.clear();
            return;
        };
        let wanted = sources(state, &path, cells).await;
        self.0.retain(|cell, title| {
            wanted.get(cell) == Some(&title.source)
                && title.checked.elapsed() < Duration::from_secs(120)
        });
        let missing: Vec<_> = wanted
            .into_iter()
            .filter(|(cell, _)| !self.0.contains_key(cell))
            .collect();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let path = path.as_path();
        let mut pending = stream::iter(missing)
            .map(|(cell, source)| async move {
                let answer = read(state, path, &cell, &source).await;
                (cell, answer)
            })
            .buffer_unordered(2);
        while let Ok(Some((cell, result))) = tokio::time::timeout_at(deadline, pending.next()).await
        {
            if let Some(title) = result {
                self.0.insert(cell, title);
            }
        }
    }

    pub(crate) fn get(&self, cell: &Cell, active: Option<&ChapterBinding>) -> Option<&str> {
        let title = self.0.get(cell)?;
        (active == Some(&title.source.selection.0))
            .then_some(title.text.as_deref())
            .flatten()
    }

    /// A neighbor or a registry check could have yielded to a withdrawal.
    pub(crate) async fn recheck(&mut self, state: &DaemonState) {
        if self.0.is_empty() {
            return;
        }
        let Some(path) = state.database_path().map(|p| history::path(&p)) else {
            self.0.clear();
            return;
        };
        let cells = self
            .0
            .iter()
            .map(|(cell, title)| (cell.clone(), title.source.selection.0.clone()))
            .collect();
        let live = sources(state, &path, cells).await;
        self.0
            .retain(|cell, title| live.get(cell) == Some(&title.source));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Chapter, Reader, Turn};
    use super::*;
    use serde_json::json;

    fn reader() -> Reader {
        Reader {
            source: "supplied_digests".to_string(),
            chapters: vec![Chapter {
                first_turn: 1,
                last_turn: 1,
                title: Some("Repair  café\ncheckout".into()),
                summary: "Private summary".into(),
                turns: None,
            }],
            latest_turn: Some(Turn {
                turn: 1,
                exchange_id: "a".into(),
                summary: "Private reply".into(),
            }),
            pending_from: None,
            pending_turn: None,
        }
    }

    // spec[verify session.title.generated+2]
    #[test]
    fn rex_uses_only_the_latest_verified_chapter_title() {
        assert_eq!(
            chapter_title(reader()).as_deref(),
            Some("Repair café checkout")
        );
        let mut missing = reader();
        missing.chapters[0].title = None;
        assert!(chapter_title(missing).is_none());
        let mut stale = reader();
        stale.chapters[0].last_turn = 2;
        assert!(chapter_title(stale).is_none());
        let mut activity = reader();
        activity.source = "indexed_activity".into();
        assert!(chapter_title(activity).is_none());
        let mut invalid = reader();
        invalid.chapters[0].title = Some("a\u{1b}]0;change title".into());
        assert!(chapter_title(invalid).is_none());
    }

    // spec[verify session.title.regenerated]
    #[tokio::test]
    async fn rex_loses_a_cached_title_on_rebinding_replacement_or_withdrawal() {
        let root = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            Default::default(),
            Some(root.path().join("pool.json")),
            None,
        );
        let host = &state.host_id().0;
        let record = serde_json::from_value(json!({
            "id":"focus","host_id":host,"session_id":"pane","provider":"codex",
            "prompt":"","title":"Sample","cwd":"","project":"Guide","rex_session":"",
            "rex_block":"block:a","pid":456,"state":"working","headline":"",
            "created_at_secs":1,"updated_at_secs":2,
            "facets":{vapor_proto::NATIVE_SESSION_FACET:{"provider":"codex","id":"00000000-0000-4000-8000-000000000001"}}
        })).unwrap();
        let cell = Cell::local(&record, state.host_id()).unwrap();
        let store = state.vapor_store().unwrap();
        store.upsert_task(&record).unwrap();
        let bound = store.task_chapter_binding(host, "focus").unwrap().unwrap();
        let sid = track(root.path(), &bound).unwrap();
        let file = history::path(&state.database_path().unwrap());
        let index = SearchIndex::open_history(&file, true).unwrap();
        let publish = |turn: u64| {
            let id = |n| format!("e_{n:024x}");
            let digest = history::DigestSource {
                session_id: sid.clone(),
                exchange_id: id(turn),
                source_revision: format!("{turn:064x}"),
                turn,
                previous_exchange_id: (turn > 1).then(|| id(turn - 1)),
                member_exchange_ids: vec![id(turn)],
                local_status: None,
                started_at_secs: turn,
                project: None,
            };
            let history::DigestState::Ready {
                generation,
                expected_previous_revision,
                ..
            } = index.prepare_digest(host, &digest).unwrap()
            else {
                panic!("expected eligible")
            };
            let text = history::DigestText {
                short_turn: "Short turn".into(),
                chapter: history::ChapterText {
                    title: "Latest subject".into(),
                    summary: "Summary".into(),
                },
                finalized: None,
            };
            let result = index
                .commit_digest(host, &digest, generation, expected_previous_revision, text)
                .unwrap();
            assert!(matches!(result, history::DigestCommit::Applied { .. }));
        };
        let mut cache = PaneTitles::default();
        let mut other = bound.clone();
        other.native = Some("00000000-0000-4000-8000-000000000002".into());
        for turn in 1..=2 {
            publish(turn);
            cache.recheck(&state).await;
            assert!(cache.0.is_empty());
            let wanted = vec![(cell.clone(), bound.clone())];
            let source = sources(&state, &file, wanted).await.remove(&cell).unwrap();
            cache.0.insert(
                cell.clone(),
                Title {
                    source,
                    checked: Instant::now(),
                    text: chapter_title(reader()),
                },
            );
            cache.recheck(&state).await;
            assert!(cache.get(&cell, Some(&bound)).is_some());
            assert!(cache.get(&cell, Some(&other)).is_none());
            assert!(
                sources(&state, &file, vec![(cell.clone(), other.clone())])
                    .await
                    .is_empty()
            );
        }
        index.history_forget(host, &sid).unwrap();
        cache.recheck(&state).await;
        assert!(cache.0.is_empty());
    }
}
