// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A person opens one task's verified chronological chapter projection.

#[path = "chapter_completion.rs"]
mod completion;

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
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vapor_proto::chapters::ChapterQuery;
use vapor_search::{SearchIndex, history};
use vapor_store::ChapterBinding;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    turn: u32,
    exchange_id: String,
    summary: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chapter {
    first_turn: u32,
    last_turn: u32,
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
    if !matches!(provider.as_str(), "claude" | "codex" | "antigravity")
        || !vapor_proto::is_conversation_id(&native)
    {
        return None;
    }
    let hash = Sha256::digest(format!("{provider}:{native}").as_bytes());
    let hex = format!("{hash:x}");
    Some(format!("{provider}:{}", &hex[..24]))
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
    exclusions: bool,
    input: Option<Vec<u8>>,
}

async fn lane(path: PathBuf, host: String, sid: String) -> Result<Option<Lane>, ()> {
    crate::blocking::run(move || {
        if !path.try_exists().map_err(|_| ())? {
            return Ok(Some(Lane {
                key: vec![],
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
        let mut digests = Vec::with_capacity(rows.len());
        for row in rows {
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
    let Some(caller) = state.chapter_reads().admit() else {
        return unavailable("reader_busy");
    };
    let read_lane = || lane(dir.clone(), query.host_id.clone(), selected.1.clone());
    let mut snapshot = match read_lane().await {
        Ok(Some(v)) => v,
        Ok(None) => return unavailable("withheld"),
        Err(()) => return unavailable("host_unavailable"),
    };
    let Some(bin) = crate::trail::executable() else {
        return unavailable("reader_unavailable");
    };
    let key = witness(&query, &selected, &snapshot);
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
        return unavailable("source_unavailable");
    };
    if snapshot.exclusions {
        reader.pending_from = None;
    }
    for chapter in &mut reader.chapters {
        if !redact(&state, &mut chapter.summary).await {
            return unavailable("withheld");
        }
        for turn in chapter.turns.iter_mut().flatten() {
            if !redact(&state, &mut turn.summary).await {
                return unavailable("withheld");
            }
        }
    }
    if let Some(latest) = &mut reader.latest_turn
        && !redact(&state, &mut latest.summary).await
    {
        return unavailable("withheld");
    }
    if !verify(&bin, &selected.1, &snapshot.key).await {
        return unavailable("source_unavailable");
    }
    if !matches!(binding(&state,&query).await,Ok(Some(ref now)) if now==&selected) {
        return unavailable("scope_changed");
    }
    let Ok(Some(current)) = read_lane().await else {
        return unavailable("scope_changed");
    };
    if current.key != snapshot.key
        || current.exclusions != snapshot.exclusions
        || witness(&query, &selected, &current) != key
    {
        return unavailable("scope_changed");
    }
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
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
            },
            "trail".into(),
        );
        let mut lane = Lane {
            key: vec![SourceRevision {
                exchange_id: "turn".into(),
                expected_revision: "source".into(),
                digest_revision: 1,
            }],
            exclusions: false,
            input: Some(b"one".to_vec()),
        };
        let original = witness(&query, &selected, &lane).unwrap();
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
          "prompt":"","title":"Sample","cwd":"","project":"","rex_session":"","state":"working","headline":"",
          "created_at_secs":1,"updated_at_secs":2,"facets":{vapor_proto::NATIVE_SESSION_FACET:{"provider":"codex","id":native}}})).unwrap();
        state.vapor_store().unwrap().upsert_task(&record).unwrap();
        let bound = state
            .vapor_store()
            .unwrap()
            .task_chapter_binding(&host, "focus")
            .unwrap()
            .unwrap();
        let sid = track(root.path(), &bound).unwrap();
        let file = history::path(&state.database_path().unwrap());
        let index = SearchIndex::open_history(&file, true).unwrap();
        index.history_forget(&host, &sid).unwrap();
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
    }
}
