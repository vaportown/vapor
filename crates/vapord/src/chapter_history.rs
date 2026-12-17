// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person opens one task's verified chronological chapter projection.

#[path = "chapter_completion.rs"]
mod completion;
#[path = "chapter_excerpt.rs"]
mod excerpt;
#[path = "chapter_media.rs"]
pub(super) mod media;

use super::{Origin, refusal};
use crate::trail::revisions::{SourceRevision, pipe, verify};
use crate::{events_v2::Guard, state::DaemonState};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use vapor_proto::chapters::{
    ChapterQuery, ChapterSummary, PendingTurn, SessionSummaries, SessionSummary,
    SessionSummaryQuery, TurnSummary as Turn,
};
use vapor_search::{SearchIndex, history};
use vapor_store::ChapterBinding;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chapter {
    first_turn: u32,
    last_turn: u32,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    turns: Option<Vec<Turn>>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reader {
    source: String,
    chapters: Vec<Chapter>,
    latest_turn: Option<Turn>,
    pending_from: Option<u32>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pending_turn: Option<PendingTurn>,
}

#[derive(Serialize)]
struct Report {
    state: &'static str,
    host_id: String,
    task_id: String,
    session_id: Option<String>,
    trail_session_id: String,
    #[serde(flatten)]
    reader: Reader,
}

fn track(home: &Path, binding: &ChapterBinding) -> Option<String> {
    let native = binding.native.as_deref();
    let mut bound: Option<(String, String)> =
        native.map(|id| (binding.provider.clone(), id.to_owned()));
    if let Some(wrapper) = binding
        .wrapper
        .as_deref()
        .filter(|s| s.starts_with("mission-"))
    {
        let sources = vapor_providers::mission_receipts::sources(home, wrapper).ok()??;
        if sources.is_empty() {
            return None;
        }
        for (_, source) in sources {
            if source.harness != binding.provider {
                return None;
            }
            if bound
                .as_ref()
                .is_some_and(|(p, id)| p != &source.harness || id != &source.id)
            {
                return None;
            }
            bound = Some((source.harness, source.id));
        }
    }
    let (provider, native) = bound?;
    vapor_app_core::presenter::trail_session_id(&provider, &native)
}

#[derive(Serialize)]
struct TrailDigest {
    turn: u64,
    exchange_id: String,
    revision: u32,
    previous_revision: u32,
    starts_chapter: bool,
    turn_summary: String,
    chapter_summary: String,
}

struct Lane {
    key: Vec<SourceRevision>,
    titles: BTreeMap<(u64, u64), String>,
    exclusions: bool,
    input: Option<Vec<u8>>,
}

async fn lane(path: PathBuf, host: String, sid: String) -> Result<Option<Lane>, ()> {
    crate::blocking::run(move || {
        if !path.try_exists().map_err(|_| ())? {
            if !completion::permitted_on_disk(&path, &host, &sid)? {
                return Ok(None);
            }
            return Ok(Some(Lane {
                key: vec![],
                titles: BTreeMap::new(),
                exclusions: false,
                input: None,
            }));
        }
        let db = SearchIndex::open_history(&path, false).map_err(|_| ())?;
        let Some(rows) = db.digest_lane(&host, &sid).map_err(|_| ())? else {
            return Ok(None);
        };
        let exclusions = db
            .history_session_has_exclusions(&host, &sid)
            .map_err(|_| ())?;
        if exclusions && rows.is_empty() {
            return Ok(None);
        }
        let mut key = Vec::with_capacity(rows.len());
        let mut titles = BTreeMap::new();
        let mut first = 1;
        let mut digests = Vec::with_capacity(rows.len());
        for row in rows {
            if row.starts_chapter {
                first = row.turn;
            }
            if let Some(title) = row.chapter_title {
                titles.insert((first, row.turn), title);
            }
            key.push(SourceRevision {
                exchange_id: row.exchange_id.clone(),
                expected_revision: row.source_revision,
                digest_revision: row.revision,
            });
            digests.push(TrailDigest {
                turn: row.turn,
                exchange_id: row.exchange_id,
                revision: u32::try_from(row.revision).map_err(|_| ())?,
                previous_revision: u32::try_from(row.previous_revision).map_err(|_| ())?,
                starts_chapter: row.starts_chapter,
                turn_summary: row.short_turn,
                chapter_summary: row.chapter_so_far,
            });
        }
        let input = if digests.is_empty() {
            None
        } else {
            let bytes =
                serde_json::to_vec(&json!({"finished_turns": digests.len(), "digests": digests}))
                    .map_err(|_| ())?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err(());
            }
            Some(bytes)
        };
        Ok(Some(Lane {
            key,
            titles,
            exclusions,
            input,
        }))
    })
    .await
    .map_err(|_| ())?
}

/// Only a supplied, revision-bound digest lane has a witness today. Indexed
/// activity is computed inside Trail's own SQLite read transaction; the existing
/// protocol returns no snapshot identity for it. It gets an independent read.
fn witness(
    query: &ChapterQuery,
    binding: &(ChapterBinding, String),
    lane: &Lane,
) -> Option<[u8; 32]> {
    let first = query.expand?;
    let input = lane.input.as_ref()?;
    if lane.key.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            &query.host_id,
            &query.task_id,
            &query.session_id,
            &binding.0.provider,
            &binding.0.wrapper,
            &binding.0.native,
            &binding.1,
            first,
            lane.exclusions,
            &lane.key,
        ),
    )
    .ok()?;
    for (span, title) in &lane.titles {
        serde_json::to_writer(&mut hash, &(span, title)).ok()?;
    }
    // The exact bounded input also binds the digest revision, headings and text.
    hash.update(input);
    Some(hash.finalize().into())
}

async fn project(
    bin: PathBuf,
    sid: String,
    input: Option<Vec<u8>>,
    expand: Option<u32>,
) -> Option<Bytes> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["chapters", "--from-session", &sid]);
    if input.is_some() {
        cmd.arg("--verify-digests");
    }
    if let Some(n) = expand {
        cmd.args(["--expand", &n.to_string()]);
    }
    pipe(cmd, input.as_deref(), MAX_BYTES)
        .await
        .map(Bytes::from)
}

fn unavailable(reason: &str) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"state":"unavailable","reason":reason})),
    )
        .into_response()
}

pub(super) async fn binding(
    state: &DaemonState,
    query: &ChapterQuery,
) -> Result<Option<(ChapterBinding, String)>, ()> {
    let host = state.host_id().0.clone();
    let db = state.vapor_store().map_err(|_| ())?;
    let task_id = query.task_id.clone();
    let home = state.effective_home_dir();
    crate::blocking::run(move || {
        let Some(row) = db.task_chapter_binding(&host, &task_id).map_err(|_| ())? else {
            return Ok(None);
        };
        Ok(track(&home, &row).map(|sid| (row, sid)))
    })
    .await
    .map_err(|_| ())?
}

#[derive(Clone, PartialEq)]
struct SourceFile {
    path: PathBuf,
    identity: vapor_os::import_file::FileVersion,
}

impl SourceFile {
    fn observe(path: &Path) -> Option<Self> {
        if path.canonicalize().ok()?.as_path() != path {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            identity: vapor_os::import_file::file_version(path, 128 * 1024 * 1024).ok()?,
        })
    }

    fn for_run(home: &Path, run: &str) -> Option<Self> {
        let sources = vapor_providers::mission_receipts::sources(home, run).ok()??;
        let (_, first) = sources.first()?;
        if !sources.iter().all(|(_, source)| {
            source.path == first.path && source.harness == first.harness && source.id == first.id
        }) {
            return None;
        }
        Self::observe(&first.path)
    }
}

#[derive(PartialEq)]
pub(crate) struct MissionCompletion {
    selected: (ChapterBinding, String),
    file: SourceFile,
    path: PathBuf,
    pub(crate) exchange_id: String,
    pub(crate) ended_at_ms: u64,
    pub(crate) revision: String,
}

impl MissionCompletion {
    pub(crate) fn still_current(
        &self,
        row: Option<ChapterBinding>,
        home: &Path,
        host: &str,
    ) -> bool {
        self.selected
            .0
            .wrapper
            .as_ref()
            .is_some_and(|run| SourceFile::for_run(home, run).as_ref() == Some(&self.file))
            && matches!(row, Some(row) if row == self.selected.0 && track(home, &row).as_ref() == Some(&self.selected.1))
            && completion::permitted_on_disk(&self.path, host, &self.selected.1) == Ok(true)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentTurn {
    exchange_id: String,
    ended_at_ms: u64,
    source_revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentResult {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    current_completed: Option<CurrentTurn>,
}

/// Fixed, content-free witness for the checkpoint required by one enrolled Mission pass.
pub(crate) async fn mission_completion(
    state: &DaemonState,
    run: &str,
) -> Result<Option<MissionCompletion>, ()> {
    let _slot = state.chapter_reads().admit().ok_or(())?;
    let query = ChapterQuery {
        host_id: state.host_id().0.clone(),
        task_id: run.to_owned(),
        session_id: Some(run.to_owned()),
        expand: None,
        completion_only: true,
    };
    // The wrapper samples its still-open transcript on a 15-second heartbeat.
    // A short first turn can finish before its first sample is persisted.
    let Some(selected) = binding(state, &query).await? else {
        return Ok(None);
    };
    if selected.0.wrapper.as_deref() != Some(run) {
        return Err(());
    }
    let home = state.effective_home_dir();
    let owned_run = run.to_owned();
    let Some(file) = crate::blocking::run(move || SourceFile::for_run(&home, &owned_run))
        .await
        .map_err(|_| ())?
    else {
        return Ok(None);
    };
    let path = history::path(&state.database_path().ok_or(())?);
    let source_path = file.path.to_str().ok_or(())?;
    let source_hash = format!(
        "{:x}",
        Sha256::digest(format!("{}:{}", selected.0.provider, source_path).as_bytes())
    );
    let bytes = match completion::verified_bytes(
        state,
        &query,
        &selected,
        &path,
        &["--current-completion", "--source-key", &source_hash[..24]],
    )
    .await
    {
        Ok(bytes) => bytes,
        Err("source_unavailable") => return Ok(None),
        Err(_) => return Err(()),
    };
    let current: CurrentResult = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let Some(r) = current.current_completed else {
        return Ok(None);
    };
    if !r.exchange_id.strip_prefix("e_").is_some_and(|id| {
        id.len() == 24
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) || r.ended_at_ms == 0
        || !vapor_proto::session_approval::valid_checkpoint_witness(&r.source_revision)
    {
        return Err(());
    }
    let before = file.clone();
    if !crate::blocking::run(move || SourceFile::observe(&before.path).as_ref() == Some(&before))
        .await
        .map_err(|_| ())?
    {
        return Err(());
    }
    Ok(Some(MissionCompletion {
        selected,
        file,
        path,
        exchange_id: r.exchange_id,
        ended_at_ms: r.ended_at_ms,
        revision: r.source_revision,
    }))
}

// spec[impl session.timeline.not-stored]
pub(super) async fn read(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    Query(query): Query<ChapterQuery>,
) -> Response {
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    if !query.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if query.host_id != state.host_id().0 {
        return unavailable("scope_changed");
    }
    let selected = match binding(&state, &query).await {
        Ok(Some(v)) => v,
        Ok(None) => return unavailable("source_unavailable"),
        Err(()) => return unavailable("host_unavailable"),
    };
    if query
        .session_id
        .as_ref()
        .is_some_and(|observed| selected.0.wrapper.as_ref() != Some(observed))
    {
        return unavailable("scope_changed");
    }
    let Some(dir) = state.database_path().map(|db| history::path(&db)) else {
        return unavailable("host_unavailable");
    };
    if query.completion_only {
        return completion::read(&state, query, &selected, dir).await;
    }
    let (reader, receipt) = match verified(&state, &query, &selected, dir, View::Detail).await {
        Ok(result) => result,
        Err(reason) => return unavailable(reason),
    };
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    if !receipt.preview_current(&state) {
        return unavailable("scope_changed");
    }
    let report = Report {
        state: "ready",
        host_id: query.host_id,
        task_id: query.task_id,
        session_id: selected.0.wrapper,
        trail_session_id: selected.1,
        reader,
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response()
}

#[derive(Clone)]
struct BatchReceipt {
    binding: (ChapterBinding, String),
    last_revision: u64,
    exclusions: bool,
    preview: Option<Arc<super::chapter_reads::Preview>>,
    excerpt: Option<excerpt::Candidate>,
}

impl BatchReceipt {
    fn binding_current(&self, state: &DaemonState, task: &str) -> bool {
        let host = &state.host_id().0;
        let (bound, sid) = &self.binding;
        let Ok(db) = state.vapor_store() else {
            return false;
        };
        let Ok(Some(now)) = db.task_chapter_binding(host, task) else {
            return false;
        };
        &now == bound && track(&state.effective_home_dir(), &now).as_ref() == Some(sid)
    }

    /// A slower neighbor can leave a finished row waiting for several seconds.
    /// Recheck its local dependencies immediately before publishing the batch.
    fn current(&self, state: &DaemonState, index: &SearchIndex, task: &str) -> bool {
        let host = &state.host_id().0;
        let sid = &self.binding.1;
        if !self.binding_current(state, task) {
            return false;
        }
        let Ok(Some(rows)) = index.digest_lane(host, sid) else {
            return false;
        };
        rows.last().map_or(0, |turn| turn.revision) == self.last_revision
            && index.history_session_has_exclusions(host, sid).ok() == Some(self.exclusions)
            && self.preview_current(state)
    }

    // An excerpt never needs to create a history database. Distinguish a
    // missing file from a damaged database or an unsafe directory.
    fn current_without_index(
        &self,
        state: &DaemonState,
        row: &SessionSummary,
        path: &Path,
    ) -> bool {
        // A newer reply can share a row with an earlier digest. Without
        // its index we cannot verify the chapter that accompanies the reply.
        self.last_revision == 0
            && row.source == "indexed_activity"
            && row.reply_excerpt.is_some()
            && self.binding_current(state, &row.task_id)
            && completion::permitted_on_disk(path, &state.host_id().0, &self.binding.1) == Ok(true)
            && matches!(path.try_exists(), Ok(false))
    }

    /// Binding checks and other rows can finish after the inference. Recheck
    /// the exact in-memory preview after the last await on each response path.
    fn preview_current(&self, state: &DaemonState) -> bool {
        self.preview.as_ref().is_none_or(|prior| {
            state
                .chapter_reads()
                .pending(&self.binding.1)
                .is_some_and(|now| Arc::ptr_eq(prior, &now))
        })
    }
}

// spec[impl session.title.not-redundant]
fn display_title(
    candidate: Option<String>,
    summary: &str,
    project: &str,
    latest: Option<&str>,
) -> Option<String> {
    let distinct = |title: &String| {
        let title = title.trim().to_lowercase();
        !title.is_empty()
            && title != project.trim().to_lowercase()
            && latest.is_none_or(|turn| title != turn.trim().to_lowercase())
    };
    candidate
        .filter(distinct)
        .or_else(|| vapor_core::naming::title_from_intent(summary).filter(distinct))
}

enum View {
    Detail,
    Compact { reply_excerpt: bool },
}

async fn verified(
    state: &DaemonState,
    query: &ChapterQuery,
    selected: &(ChapterBinding, String),
    dir: PathBuf,
    view: View,
) -> Result<(Reader, BatchReceipt), &'static str> {
    let Some(caller) = state.chapter_reads().admit() else {
        return Err("reader_busy");
    };
    let read_lane = || lane(dir.clone(), query.host_id.clone(), selected.1.clone());
    let mut snapshot = match read_lane().await {
        Ok(Some(v)) => v,
        Ok(None) => return Err("withheld"),
        Err(()) => return Err("host_unavailable"),
    };
    let preview = state.chapter_reads().pending(&selected.1).filter(|p| {
        !snapshot.exclusions
            && p.turn.turn as usize == snapshot.key.len() + 1
            && p.previous == snapshot.key.last().map_or(0, |row| row.digest_revision)
    });
    // A legacy or unbound grid never starts a reader for a row without a digest.
    let compact = matches!(view, View::Compact { .. });
    let can_excerpt = matches!(
        view,
        View::Compact {
            reply_excerpt: true
        }
    ) && preview.is_none()
        && !snapshot.exclusions;
    if compact && !can_excerpt && snapshot.input.is_none() && preview.is_none() {
        return Err("no_digest");
    }
    let Some(bin) = crate::trail::executable() else {
        return Err("reader_unavailable");
    };
    let key = witness(query, selected, &snapshot);
    let expected = if snapshot.input.is_some() {
        "supplied_digests"
    } else {
        "indexed_activity"
    };
    let read = project(
        bin.clone(),
        selected.1.clone(),
        snapshot.input.take(),
        query.expand,
    );
    let Some(mut reader) = caller.read(key, read).await.and_then(|bytes| {
        serde_json::from_slice::<Reader>(&bytes)
            .ok()
            .filter(|reader| reader.source == expected)
    }) else {
        return Err("source_unavailable");
    };
    let excerpt = if can_excerpt && expected == "indexed_activity" {
        let turn = reader.latest_turn.as_ref().ok_or("source_unavailable")?;
        Some(
            excerpt::read(state, &bin, &selected.1, turn)
                .await
                .ok_or("source_unavailable")?,
        )
    } else if can_excerpt && let Some(next) = reader.pending_from {
        // An earlier summary can outlive the helper. Keep its chapter and
        // load only the latest unsummarized reply from the same conversation.
        let indexed = project(bin.clone(), selected.1.clone(), None, None)
            .await
            .and_then(|bytes| serde_json::from_slice::<Reader>(&bytes).ok())
            .filter(|index| index.source == "indexed_activity");
        if let Some(turn) = indexed.and_then(|index| index.latest_turn)
            && turn.turn >= next
        {
            excerpt::read(state, &bin, &selected.1, &turn).await
        } else {
            None
        }
    } else {
        None
    };
    if snapshot.exclusions {
        reader.pending_from = None;
    }
    if let Some(latest) = &mut reader.latest_turn
        && !redact(state, &mut latest.summary).await
    {
        return Err("withheld");
    }
    for chapter in &mut reader.chapters {
        let span = (u64::from(chapter.first_turn), u64::from(chapter.last_turn));
        chapter.title = snapshot.titles.get(&span).cloned();
        if let Some(title) = &mut chapter.title
            && !redact(state, title).await
        {
            return Err("withheld");
        }
        if !redact(state, &mut chapter.summary).await {
            return Err("withheld");
        }
        for turn in chapter.turns.iter_mut().flatten() {
            if !redact(state, &mut turn.summary).await {
                return Err("withheld");
            }
        }
        if expected == "supplied_digests" {
            // Redact the complete source before shortening it. A shortened private
            // value may no longer match the registered string.
            let latest = chapter
                .turns
                .as_ref()
                .and_then(|turns| turns.last())
                .or_else(|| {
                    reader
                        .latest_turn
                        .as_ref()
                        .filter(|last| last.turn == chapter.last_turn)
                });
            chapter.title = display_title(
                chapter.title.take(),
                &chapter.summary,
                &selected.0.project,
                latest.map(|last| last.summary.as_str()),
            );
        }
    }
    if let Some(p) = &preview {
        let turn = display_pending(state, &p.turn).await?;
        snapshot.key.push(SourceRevision {
            exchange_id: turn.exchange_id.clone(),
            expected_revision: p.revision.clone(),
            digest_revision: 0,
        });
        reader.pending_from = Some(turn.turn);
        reader.pending_turn = Some(turn);
    }
    if !verify(&bin, &selected.1, &snapshot.key).await {
        return Err("source_unavailable");
    }
    if preview.is_some() {
        snapshot.key.pop();
    }
    if !matches!(binding(state,query).await,Ok(Some(ref now)) if now==selected) {
        return Err("scope_changed");
    }
    let Ok(Some(current)) = read_lane().await else {
        return Err("scope_changed");
    };
    if current.key != snapshot.key
        || current.titles != snapshot.titles
        || current.exclusions != snapshot.exclusions
        || witness(query, selected, &current) != key
    {
        return Err("scope_changed");
    }
    let receipt = BatchReceipt {
        binding: selected.clone(),
        last_revision: snapshot.key.last().map_or(0, |row| row.digest_revision),
        exclusions: snapshot.exclusions,
        preview,
        excerpt,
    };
    Ok((reader, receipt))
}

fn displayable(row: &SessionSummary) -> bool {
    // A replacement can expand a formerly valid field. Keep other requested
    // rows available when one can no longer fit a client's chapter view.
    let bounded = |text: &str, cap| !text.trim().is_empty() && text.chars().count() <= cap;
    let chapter = &row.chapter;
    let last = chapter.last_turn;
    row.valid_excerpt()
        && chapter.first_turn > 0
        && chapter.first_turn <= last
        && row.latest_turn.turn == last
        && !row.latest_turn.exchange_id.is_empty()
        && chapter
            .title
            .as_ref()
            .is_none_or(|title| bounded(title, 96))
        && bounded(&chapter.summary, 2048)
        && bounded(&row.latest_turn.summary, 512)
        && row.pending_from.is_none_or(|turn| {
            turn > 0
                && (last.checked_add(1) == Some(turn)
                    || (row.source == "indexed_activity" && turn <= last))
        })
        && row.pending_turn.as_ref().is_none_or(|preview| {
            !preview.exchange_id.is_empty() && row.pending_from == Some(preview.turn)
        })
}

fn publish_rows(
    state: &DaemonState,
    ready: Vec<(SessionSummary, BatchReceipt)>,
) -> Vec<SessionSummary> {
    ready
        .into_iter()
        .filter_map(|(row, receipt)| {
            (displayable(&row)
                && receipt.preview_current(state)
                && row.reply_excerpt.as_ref() == receipt.excerpt.as_ref().map(|e| &e.turn)
                && (row.reply_excerpt.is_none()
                    || state.chapter_reads().pending(&receipt.binding.1).is_none()))
            .then_some(row)
        })
        .collect()
}

pub(super) async fn summaries(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Origin,
    headers: HeaderMap,
    Json(query): Json<SessionSummaryQuery>,
) -> Response {
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    if !query.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if query.host_id != state.host_id().0 {
        return StatusCode::CONFLICT.into_response();
    }
    let Some(dir) = state.database_path().map(|db| history::path(&db)) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Share admission with detail readers. A slow row cannot block the entire grid.
    let has_excerpts = query.tasks.iter().any(|task| task.reply_excerpt);
    let rows = stream::iter(query.tasks)
        .map(|item| {
            let state = &state;
            let dir = dir.clone();
            let selected = ChapterQuery {
                host_id: query.host_id.clone(),
                task_id: item.task_id,
                session_id: item.session_id,
                expand: None,
                completion_only: false,
            };
            async move {
                let binding = binding(state, &selected).await.ok()??;
                // A wrapper can move to another conversation before its task update arrives.
                if binding.0.wrapper != selected.session_id
                    || item
                        .trail_session_id
                        .as_ref()
                        .is_some_and(|trail| *trail != binding.1)
                {
                    return None;
                }
                let view = View::Compact {
                    reply_excerpt: item.reply_excerpt,
                };
                let (mut reader, receipt) =
                    verified(state, &selected, &binding, dir, view).await.ok()?;
                let chapter = reader.chapters.pop()?;
                let latest_turn = reader.latest_turn?;
                let row = SessionSummary {
                    task_id: selected.task_id,
                    session_id: selected.session_id,
                    trail_session_id: item.trail_session_id,
                    source: reader.source,
                    chapter: ChapterSummary {
                        first_turn: chapter.first_turn,
                        last_turn: chapter.last_turn,
                        summary: chapter.summary,
                        title: chapter.title,
                    },
                    latest_turn,
                    pending_from: reader.pending_from,
                    pending_turn: reader.pending_turn,
                    reply_excerpt: None,
                };
                Some((row, receipt))
            }
        })
        .buffer_unordered(2);
    let mut rows = Box::pin(rows);
    let mut ready = Vec::new();
    let mut candidates = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    let read_until = if has_excerpts {
        deadline - std::time::Duration::from_secs(2)
    } else {
        deadline
    };
    while let Ok(Some(row)) = tokio::time::timeout_at(read_until, rows.next()).await {
        if let Some((row, receipt)) = row {
            if receipt.excerpt.is_some() {
                candidates.push((row, receipt));
            } else {
                ready.push((row, receipt));
            }
        }
    }
    // Drop slow readers and free their admission slots before the final check.
    drop(rows);
    let checked = stream::iter(candidates)
        .map(|(mut row, receipt)| {
            let state = &state;
            async move {
                let candidate = receipt.excerpt.as_ref()?;
                if !candidate.current(state, &receipt.binding.1).await {
                    return None;
                }
                row.reply_excerpt = Some(candidate.turn.clone());
                Some((row, receipt))
            }
        })
        .buffer_unordered(2);
    futures_util::pin_mut!(checked);
    while let Ok(Some(row)) = tokio::time::timeout_at(deadline, checked.next()).await {
        ready.extend(row);
    }
    let sessions = if ready.is_empty() {
        Vec::new()
    } else {
        let state = state.clone();
        let path = dir.clone();
        crate::blocking::run(move || {
            let index = SearchIndex::open_history(&path, false).ok();
            ready
                .into_iter()
                .filter(|(row, receipt)| match &index {
                    Some(db) => receipt.current(&state, db, &row.task_id),
                    None => receipt.current_without_index(&state, row, &path),
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    };
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    let response = SessionSummaries {
        host_id: query.host_id.clone(),
        sessions: publish_rows(&state, sessions),
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
}

async fn display_pending(
    state: &DaemonState,
    original: &PendingTurn,
) -> Result<PendingTurn, &'static str> {
    let mut turn = original.clone();
    if !redact(state, &mut turn.request).await || !redact(state, &mut turn.response).await {
        return Err("withheld");
    }
    // A protected value can cross the display boundary or gain characters
    // during replacement. Limit both fields only after checking them in full.
    turn.request = turn.request.chars().take(2048).collect();
    turn.response = turn.response.chars().take(2048).collect();
    Ok(turn)
}

async fn redact(state: &DaemonState, text: &mut String) -> bool {
    match state
        .checked_name_text(history::scrub(&std::mem::take(text)))
        .await
    {
        Ok(clean) => {
            *text = clean;
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;
    use vapor_proto::LeaseToken;
    use vapor_providers::mission_receipts::{self, Source};

    #[test]
    fn summary_batch_omits_only_rows_invalid_after_redaction() {
        let baseline: SessionSummary = serde_json::from_value(json!({
            "task_id":"a","source":"supplied_digests",
            "chapter":{"first_turn":1,"last_turn":2,"title":"Review","summary":"Reviewed both sizes."},
            "latest_turn":{"turn":2,"exchange_id":"b","summary":"Checked the layout."},
            "pending_from":3
        })).unwrap();
        assert!(displayable(&baseline));
        let mut old = baseline.clone();
        old.pending_from = Some(2);
        assert!(!displayable(&old));
        old.source = "indexed_activity".into();
        assert!(displayable(&old));
        old.pending_from = Some(4);
        assert!(!displayable(&old));
        for (kind, limit) in [("title", 96), ("chapter", 2048), ("turn", 512)] {
            let mut row = baseline.clone();
            let field = |row: &mut SessionSummary, value| match kind {
                "title" => row.chapter.title = Some(value),
                "chapter" => row.chapter.summary = value,
                _ => row.latest_turn.summary = value,
            };
            field(&mut row, "字".repeat(limit));
            assert!(displayable(&row));
            field(&mut row, "字".repeat(limit + 1));
            assert_eq!(
                [&row, &baseline]
                    .into_iter()
                    .filter(|r| displayable(r))
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn preview_rechecks_registered_values_before_shortening_both_fields() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state.set_local_token("fixture".into());
        state.set_connections(true);
        let record = history::DigestSource {
            session_id: "chosen".into(),
            exchange_id: "exchange".into(),
            source_revision: "revision".into(),
            turn: 1,
            previous_exchange_id: None,
            member_exchange_ids: vec![],
            local_status: None,
            started_at_secs: 0,
            project: None,
        };
        let value = "fixture-value";
        let request = format!("{}{value}", "字 ".repeat(1021));
        let response = format!("{}{value}", "字 ".repeat(1017));
        let _guard = state.chapter_reads().begin(&record, 0, &request, &response);
        let registration = json!({
            "name": "forge", "kind": "bearer", "hosts": ["api.example.com"],
            "about": "Synthetic fixture", "value_b64": STANDARD.encode(value)
        });
        let status = crate::http::router(state.clone())
            .oneshot(
                Request::post("/v2/connections/add")
                    .header("authorization", "Bearer fixture")
                    .header("content-type", "application/json")
                    .body(Body::from(registration.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status();
        assert!(status.is_success(), "{status}");
        let pending = state.chapter_reads().pending("chosen").unwrap();
        let row = display_pending(&state, &pending.turn).await.unwrap();
        assert!(!row.request.contains("fixt"));
        assert!(row.request.ends_with("[conne"));
        assert_eq!(row.response.chars().count(), 2048);
        let excerpt = excerpt::shorten(&state, format!("Published {value} in the build."))
            .await
            .unwrap();
        assert!(excerpt.starts_with("Published "));
        assert!(excerpt.ends_with(" in the build."));
        assert!(!excerpt.contains(value));
    }

    // spec[verify session.title.not-redundant]
    #[test]
    fn a_late_session_binding_does_not_repeat_the_project_or_turn_as_its_title() {
        let choose = |candidate: &str, summary: &str| {
            display_title(
                Some(candidate.to_owned()),
                summary,
                "guide",
                Some("Rebuilt the guide."),
            )
        };
        assert_eq!(
            choose("Guide", "Restore the preset.").as_deref(),
            Some("Restore the preset.")
        );
        assert_eq!(choose("Rebuilt the guide.", "Guide"), None);
        assert_eq!(
            choose("Guide preset", "Rebuilt the guide.").as_deref(),
            Some("Guide preset")
        );
    }

    #[test]
    fn expansion_witness_binds_exact_task_source_revision_and_input() {
        let mut query = ChapterQuery {
            host_id: "host".into(),
            task_id: "task".into(),
            session_id: Some("observed".into()),
            expand: Some(1),
            completion_only: false,
        };
        let mut selected = (
            ChapterBinding {
                provider: "claude".into(),
                wrapper: Some("observed".into()),
                native: Some("native".into()),
                project: "Guide".into(),
            },
            "trail".into(),
        );
        let mut lane = Lane {
            titles: BTreeMap::new(),
            key: vec![SourceRevision {
                exchange_id: "turn".into(),
                expected_revision: "source".into(),
                digest_revision: 1,
            }],
            exclusions: false,
            input: Some(b"one".to_vec()),
        };
        let original = witness(&query, &selected, &lane).unwrap();
        lane.titles.insert((1, 1), "New title".into());
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        lane.titles.clear();
        for changed in [
            ChapterQuery {
                host_id: "other".into(),
                ..query.clone()
            },
            ChapterQuery {
                task_id: "other".into(),
                ..query.clone()
            },
        ] {
            assert_ne!(Some(original), witness(&changed, &selected, &lane));
        }
        query.session_id = None;
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        query.session_id = Some("observed".into());
        selected.0.wrapper = None;
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        selected.0.wrapper = query.session_id.clone();
        selected.1.push('x');
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        selected.1.pop();
        lane.exclusions = true;
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        lane.exclusions = false;
        lane.key[0].expected_revision.push('x');
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        lane.key[0].expected_revision.pop();
        lane.input = Some(b"two".to_vec());
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        lane.input = Some(b"one".to_vec());
        assert_eq!(Some(original), witness(&query, &selected, &lane));
        query.expand = Some(2);
        assert_ne!(Some(original), witness(&query, &selected, &lane));
        query.expand = None;
        assert!(witness(&query, &selected, &lane).is_none());
        query.expand = Some(1);
        lane.input = None;
        assert!(witness(&query, &selected, &lane).is_none());
    }

    #[test]
    fn completion_query_requires_a_wrapper_and_a_strict_metadata_envelope() {
        let scope = |extra: serde_json::Value| {
            let mut v = json!({"host_id":"host","task_id":"focus","completion_only":true});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<ChapterQuery>(v)
                .ok()
                .is_some_and(|q| q.valid())
        };
        assert!(scope(json!({"session_id":"pane"})));
        assert!(!scope(json!({})));
        assert!(!scope(json!({"session_id":"pane","expand":1})));
        let item = json!({"exchange_id":"e_000000000000000000000001","ended_at_ms":50});
        let valid = |v: serde_json::Value| {
            completion::parse(&serde_json::to_vec(&v).unwrap(), 100).is_some()
        };
        assert!(valid(json!({"latest_completed":null})));
        assert!(valid(json!({"latest_completed":item})));
        for invalid in [
            json!({}),
            json!({"latest_completed":null,"summary":"private"}),
            json!({"latest_completed":{"exchange_id":"wrong","ended_at_ms":50}}),
            json!({"latest_completed":{"exchange_id":item["exchange_id"],"ended_at_ms":101}}),
            json!({"latest_completed":{"exchange_id":item["exchange_id"],"ended_at_ms":0}}),
            json!({"latest_completed":{"exchange_id":item["exchange_id"],"ended_at_ms":10,"title":"private"}}),
        ] {
            assert!(!valid(invalid));
        }
    }

    #[test]
    fn a_mission_resolves_only_when_all_segments_agree_with_its_current_task() {
        let tmp = tempfile::tempdir().unwrap();
        let id = "00000000-0000-4000-8000-000000000001".to_owned();
        let run = format!("mission-{}", "1".repeat(32));
        let mut binding = ChapterBinding {
            provider: "claude".into(),
            wrapper: Some(run.clone()),
            native: None,
            project: "Guide".into(),
        };
        let mut source = Source {
            harness: "codex".into(),
            id: id.clone(),
            path: tmp.path().join("synthetic.jsonl"),
        };
        assert!(track(tmp.path(), &binding).is_none());
        mission_receipts::prepare(tmp.path(), &run).unwrap();
        mission_receipts::start_segment(tmp.path(), &run, LeaseToken(1)).unwrap();
        mission_receipts::observe(tmp.path(), &run, LeaseToken(1), &source).unwrap();
        assert!(track(tmp.path(), &binding).is_none());
        binding.provider = "codex".into();
        let expected = track(tmp.path(), &binding).unwrap();
        binding.native = Some(id);
        assert_eq!(
            track(tmp.path(), &binding).as_deref(),
            Some(expected.as_str())
        );
        source.id = "00000000-0000-4000-8000-000000000002".into();
        mission_receipts::start_segment(tmp.path(), &run, LeaseToken(2)).unwrap();
        mission_receipts::observe(tmp.path(), &run, LeaseToken(2), &source).unwrap();
        assert!(track(tmp.path(), &binding).is_none());
    }

    #[tokio::test]
    async fn host_change_and_withdrawal_close_the_chapter_reader_before_trail_runs() {
        let root = tempfile::tempdir().unwrap();
        let state = DaemonState::new(
            RoutingPolicy::default(),
            Some(root.path().join("pool.json")),
            None,
        );
        state.set_local_token("fixture-person".into());
        let host = state.host_id().0.clone();
        let native = "00000000-0000-4000-8000-000000000001";
        let record = serde_json::from_value(json!({"id":"focus","host_id":host,"session_id":"pane","provider":"codex",
          "prompt":"","title":"Sample","cwd":"","project":"Guide","rex_session":"","state":"working","headline":"",
          "created_at_secs":1,"updated_at_secs":2,"facets":{vapor_proto::NATIVE_SESSION_FACET:{"provider":"codex","id":native}}})).unwrap();
        state.vapor_store().unwrap().upsert_task(&record).unwrap();
        let bound = state
            .vapor_store()
            .unwrap()
            .task_chapter_binding(&host, "focus")
            .unwrap()
            .unwrap();
        let sid = track(root.path(), &bound).unwrap();
        assert_eq!(bound.project, "Guide");
        let file = history::path(&state.database_path().unwrap());
        let index = SearchIndex::open_history(&file, true).unwrap();
        let source = history::DigestSource {
            session_id: sid.clone(),
            exchange_id: "exchange".into(),
            source_revision: "revision".into(),
            turn: 1,
            previous_exchange_id: None,
            member_exchange_ids: vec![],
            local_status: None,
            started_at_secs: 0,
            project: None,
        };
        let preview = state
            .chapter_reads()
            .begin(&source, 0, "request", "response");
        let mut proof = BatchReceipt {
            binding: (bound, sid.clone()),
            last_revision: 0,
            exclusions: false,
            preview: state.chapter_reads().pending(&sid),
            excerpt: None,
        };
        assert!(proof.current(&state, &index, "focus"));
        // Inference can finish while a slower row checks its binding or lane.
        let mut delayed: SessionSummary = serde_json::from_value(json!({
            "task_id":"focus","session_id":"pane","source":"indexed_activity",
            "chapter":{"first_turn":1,"last_turn":1,"summary":"Sample review."},
            "latest_turn":{"turn":1,"exchange_id":"exchange","summary":"Reviewed."},
            "pending_from":1
        }))
        .unwrap();
        delayed.pending_turn = proof.preview.as_ref().map(|p| p.turn.clone());
        let mut local = delayed.clone();
        local.pending_from = None;
        local.pending_turn = None;
        local.reply_excerpt = Some(local.latest_turn.clone());
        local.trail_session_id = Some(sid.clone());
        let mut local_proof = proof.clone();
        local_proof.preview = None;
        // A slower neighbor can outlive the index. An excerpt after a
        // supplied digest cannot stand in for the missing chapter.
        let absent = root.path().join("absent").join("history.db");
        assert!(local.valid_excerpt());
        assert!(local_proof.current_without_index(&state, &local, &absent));
        assert!(!local_proof.current_without_index(&state, &local, &file));
        let mut mixed = local.clone();
        mixed.source = "supplied_digests".into();
        mixed.pending_from = Some(2);
        mixed.reply_excerpt = Some(Turn {
            turn: 2,
            exchange_id: "second".into(),
            summary: "New reply.".into(),
        });
        assert!(mixed.valid_excerpt());
        let mut prior = local_proof.clone();
        prior.last_revision = 1;
        assert!(!prior.current_without_index(&state, &mixed, &absent));
        assert!(!prior.current_without_index(&state, &local, &absent));
        assert!(!local_proof.current_without_index(&state, &mixed, &absent));
        let replies = vec![(local, local_proof)];
        assert!(publish_rows(&state, replies.clone()).is_empty());
        let rows = vec![(delayed, proof.clone())];
        assert_eq!(publish_rows(&state, rows.clone()).len(), 1);
        drop(preview);
        // A delayed response must not expose an excerpt unless its native
        // revision was checked after the other rows completed.
        assert!(publish_rows(&state, replies).is_empty());
        assert!(publish_rows(&state, rows.clone()).is_empty());
        assert!(!proof.current(&state, &index, "focus"));
        let _another = state
            .chapter_reads()
            .begin(&source, 0, "request", "response");
        assert!(publish_rows(&state, rows).is_empty());
        assert!(!proof.current(&state, &index, "focus"));
        proof.preview = state.chapter_reads().pending(&sid);
        assert!(proof.current(&state, &index, "focus"));
        index.history_forget(&host, &sid).unwrap();
        assert!(!proof.current(&state, &index, "focus"));
        let app = crate::http::router(state.clone());
        let get = |origin: &str, session: &str, token: &str, completion: bool| {
            let uri = format!(
                "/v1/history/chapters?host_id={origin}&task_id=focus&session_id={session}&completion_only={completion}"
            );
            app.clone().oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        for (origin, wrapper, reason) in [
            ("other", "pane", "scope_changed"),
            (&host, "old", "scope_changed"),
            (&host, "pane", "withheld"),
        ] {
            for completion in [false, true] {
                let res = get(origin, wrapper, "fixture-person", completion)
                    .await
                    .unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                let body: serde_json::Value =
                    serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(body, json!({"state":"unavailable","reason":reason}));
            }
        }
        let session_token = state
            .tokens()
            .issue("unrelated", "wake")
            .unwrap()
            .unwrap()
            .1;
        assert_eq!(
            get(&host, "pane", &session_token, true)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        for endpoint in ["turn", "attachment"] {
            let extra = if endpoint == "attachment" {
                format!(
                    "&expected_revision={}&attachment_id={}",
                    "a".repeat(64),
                    "f".repeat(64)
                )
            } else {
                String::new()
            };
            let original = |token: &str, wrapper: &str| {
                let uri = format!(
                    "/v1/history/{endpoint}?host_id={host}&task_id=focus&session_id={wrapper}&trail_session_id={sid}&turn=1&exchange_id=e_22635b11502532f4bbc60355{extra}"
                );
                app.clone().oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
            };
            assert_eq!(
                original(&session_token, "pane").await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
            for (wrapper, reason) in [("old", "scope_changed"), ("pane", "withheld")] {
                let res = original("fixture-person", wrapper).await.unwrap();
                assert_eq!(res.status(), StatusCode::OK);
                assert_eq!(res.headers()["cache-control"], "no-store");
                let body: serde_json::Value =
                    serde_json::from_slice(&to_bytes(res.into_body(), 4096).await.unwrap())
                        .unwrap();
                assert_eq!(body, json!({"state":"unavailable","reason":reason}));
            }
        }
        let batch = |token: &str, rows: Vec<serde_json::Value>| {
            app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/history/session-summaries")
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"host_id":host,"tasks":rows}).to_string()))
                    .unwrap(),
            )
        };
        let row = json!({"task_id":"focus","session_id":"pane"});
        assert_eq!(
            batch(&session_token, vec![row.clone()])
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            batch("fixture-person", vec![row.clone(); 2])
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let excerpt = json!({"task_id":"focus","session_id":"pane","trail_session_id":sid,"reply_excerpt":true});
        assert_eq!(
            batch(&session_token, vec![excerpt.clone()])
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let denied = batch("fixture-person", vec![excerpt]).await.unwrap();
        assert_eq!(denied.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(denied.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body, json!({"host_id":host,"sessions":[]}));
        let mut malformed = row.clone();
        malformed["trail_session_id"] = json!("codex:bad");
        assert_eq!(
            batch("fixture-person", vec![malformed])
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let mut changed = row.clone();
        changed["trail_session_id"] = json!("codex:be091036101ef54cb90cfb22");
        let reply = batch("fixture-person", vec![changed]).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body, json!({"host_id": host, "sessions": []}));
        let response = batch("fixture-person", vec![row]).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body, json!({"host_id": host, "sessions": []}));
    }
}
