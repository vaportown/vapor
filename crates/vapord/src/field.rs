// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The local Field board. An author belongs to the calling session, a file to
//! the project, and a cited summary to the transcript history that supplied it.

use crate::{DaemonState, http::PrivateJson, prompt_history::Origin, tokens::Writer};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use vapor_field::{board_project, project};
use vapor_proto::{
    TaskState,
    field::{Action, Board, Citation, PAGE, ProjectSource, Query, Request, chapter_id},
};
use vapor_store::field::Author;

pub(crate) async fn handle(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let result = crate::blocking::run(move || {
        let Some((folder, session)) = caller(&state, &writer, peer, request.folder) else {
            return Err((
                StatusCode::FORBIDDEN,
                "Use Field from a local terminal or a running Vapor session.".to_owned(),
            ));
        };
        let Some(project) = project(&folder) else {
            return Err((
                StatusCode::BAD_REQUEST,
                "Vapor could not find the project folder.".into(),
            ));
        };
        let mut board = answer(
            &state,
            &project,
            session.as_deref().map_or(Author::Person, Author::Session),
            request.action,
        )
        .map_err(|message| (StatusCode::CONFLICT, message))?;
        let source = if session.is_some() {
            ProjectSource::SessionStart
        } else {
            ProjectSource::CurrentFolder
        };
        board.project = Some(board_project(&project, source));
        Ok(board)
    })
    .await;
    match result {
        Ok(Ok(board)) => ([(header::CACHE_CONTROL, "no-store")], Json(board)).into_response(),
        Ok(Err((status, message))) => {
            (status, Json(json!({"error":message.trim_end_matches('.')}))).into_response()
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(crate) async fn checks(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<vapor_proto::verification::Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let result = crate::blocking::run(move || {
        let (folder, session) = caller(&state, &writer, peer, request.folder.clone()).ok_or((
            StatusCode::FORBIDDEN,
            "Use Field from a local terminal or a running Vapor session.".to_owned(),
        ))?;
        let db = state.vapor_store().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Vapor could not open Field.".into(),
            )
        })?;
        let writing = !matches!(
            request.action,
            vapor_proto::verification::Action::Inspect { .. }
        );
        if writing
            && session.is_some()
            && !vapor_field::verification::same_worktree(&folder, &request.folder)
        {
            return Err((
                StatusCode::CONFLICT,
                "Run the replay in the worktree where the session started.".to_owned(),
            ));
        }
        let report =
            vapor_field::verification::answer(&db, &folder, session.as_deref(), request.action)
                .map_err(|message| (StatusCode::CONFLICT, message))?;
        if writing && let Some(finding) = report.checks.first() {
            crate::home::touch(&state);
            state.mission_memory().invalidate_checks(
                &state,
                project(&folder).as_deref(),
                &finding.check.id,
            );
        }
        Ok::<_, (StatusCode, String)>(report)
    })
    .await;
    match result {
        Ok(Ok(report)) => ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response(),
        Ok(Err((status, message))) => {
            (status, Json(json!({"error":message.trim_end_matches('.')}))).into_response()
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(crate) fn caller(
    state: &DaemonState,
    writer: &Writer,
    peer: Option<crate::http::Peer>,
    folder: String,
) -> Option<(String, Option<String>)> {
    match writer {
        Writer::Person => {
            crate::connections::not_from_a_session(state, peer).ok()?;
            Some((folder, None))
        }
        Writer::Session { session } => {
            crate::connections::outside_other_sessions(
                state,
                peer,
                Some(session),
                "Use Field in one session.",
            )
            .ok()?;
            state.with_tasks(|tasks| {
                let mut live = tasks.records().filter(|t| {
                    t.session_id.as_ref().is_some_and(|id| id.0 == *session)
                        && t.host_id.as_ref() == Some(state.host_id())
                        && matches!(
                            t.state,
                            TaskState::Working | TaskState::Waiting | TaskState::Idle
                        )
                });
                let task = live.next()?;
                live.next()
                    .is_none()
                    .then(|| (task.cwd.clone(), Some(task.id.clone())))
            })?
        }
        Writer::Wrapper { .. } => None,
    }
}

fn answer(
    state: &DaemonState,
    project: &str,
    author: Author<'_>,
    action: Action,
) -> Result<Board, String> {
    let db = state
        .vapor_store()
        .map_err(|_| "Vapor could not open Field.")?;
    let now = DaemonState::now_secs;
    let entry = match action {
        Action::Read(q) => {
            let at = now();
            let page = db.field_read(project, &q, at)?;
            let mut board = Board {
                project: None,
                entries: page.entries,
                more: page.more,
                chapters: Vec::new(),
                request_impact: page.request_impact,
            };
            if q.chapters && q.kind.is_none() && q.source.as_deref().is_none_or(chapter_id) {
                let linked = q.topic.is_some() || q.file.is_some();
                if q.topic.is_none() || !page.sources.is_empty() {
                    let mut hits = chapters(state, project, &q, |id| {
                        !linked || page.sources.contains(id)
                    });
                    hits.sort_unstable_by(|a, b| {
                        b.chapter
                            .at
                            .cmp(&a.chapter.at)
                            .then_with(|| a.source.cmp(&b.source))
                    });
                    let mut page = hits
                        .into_iter()
                        .skip((q.page as usize).saturating_mul(PAGE));
                    board.chapters = page.by_ref().take(PAGE).collect();
                    board.more |= page.next().is_some();
                }
            }
            return Ok(board);
        }
        Action::Write(draft) => {
            vapor_field::check_draft(&draft)?;
            if let Some(id) = draft.source.as_deref().filter(|s| chapter_id(s)) {
                let q = Query {
                    source: Some(id.into()),
                    ..Query::default()
                };
                if chapters(state, project, &q, |_| true).is_empty() {
                    return Err("That chapter changed or is unavailable. Search again with vapor field find.".into());
                }
            }
            let reply = db.field_write_board(project, author, &draft, now)?;
            if draft.kind == vapor_proto::field::Kind::Decision {
                crate::home::touch(state);
                state
                    .mission_memory()
                    .invalidate_checks(state, Some(project), &draft.topic);
            }
            return Ok(reply);
        }
        Action::Done(id) => db.field_done(project, author, id, now)?,
    };
    Ok(Board {
        entries: vec![entry],
        ..Board::default()
    })
}

/// Sessions can resume and chapter numbers can move. Cite the original turn
/// and the words it supplied. Keep the conversation ID inside the daemon.
pub(crate) fn chapter_source(
    conversation: &str,
    turn: &vapor_search::history::DigestTurn,
) -> String {
    let mut hash = Sha256::new();
    for part in [
        conversation,
        &turn.exchange_id,
        &turn.source_revision,
        turn.chapter_title.as_deref().unwrap_or_default(),
        &turn.chapter_so_far,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.update(turn.started_at_secs.to_be_bytes());
    let digest = format!("{:x}", hash.finalize());
    format!("ch-{}", &digest[..32])
}

fn chapters(
    state: &DaemonState,
    scope: &str,
    q: &Query,
    include: impl Fn(&str) -> bool,
) -> Vec<Citation> {
    let mut folders = HashMap::new();
    let belongs = |folder: &str| {
        *folders
            .entry(folder.to_owned())
            .or_insert_with(|| project(folder).as_deref() == Some(scope))
    };
    let mut hits = Vec::new();
    let words = q.words.to_ascii_lowercase();
    crate::home::sessions::project_chapters(
        state,
        q.session.as_deref(),
        belongs,
        |(source, chapter)| {
            if chapter.at < q.since
                || q.until.is_some_and(|end| chapter.at >= end)
                || (!words.is_empty()
                    && !chapter.title.to_ascii_lowercase().contains(&words)
                    && !chapter.summary.to_ascii_lowercase().contains(&words))
            {
                return;
            }
            if q.source.as_deref().is_some_and(|id| id != source) {
                return;
            }
            let file_mention = !include(source);
            if file_mention
                && (q.topic.is_some()
                    || !q.file.as_deref().is_some_and(|path| {
                        mentions(&chapter.title, path) || mentions(&chapter.summary, path)
                    }))
            {
                return;
            }
            hits.push(Citation {
                source: source.to_owned(),
                chapter,
                file_mention,
            });
        },
    );
    hits
}

// A bare path in prose, Markdown, or a compiler location. Don't infer an
// edit or a citation from it, and don't match a suffix of another path.
fn mentions(text: &str, path: &str) -> bool {
    let delimiter = |c: char| c.is_whitespace() || "`'\"[](){},:;".contains(c);
    text.match_indices(path).any(|(start, _)| {
        let left = &text[..start];
        let right = &text[start + path.len()..];
        left.chars().next_back().is_none_or(delimiter)
            && (right.chars().next().is_none_or(delimiter)
                || right
                    .strip_prefix('.')
                    .is_some_and(|s| s.chars().next().is_none_or(char::is_whitespace)))
    })
}

#[test]
fn a_file_mention_requires_the_whole_path() {
    for sentence in [
        "src/a.rs",
        "See `src/a.rs`.",
        "At src/a.rs:3:5",
        "Edit src/a.rs. Next",
    ] {
        assert!(mentions(sentence, "src/a.rs"));
    }
    for other in [
        "lib/src/a.rs",
        "src/a.rs.bak",
        "https://example.org/src/a.rs",
        "src/a.rs/child",
    ] {
        assert!(!mentions(other, "src/a.rs"));
    }
}
