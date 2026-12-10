// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The bytes `GET /v1/forum/search` returned before Forum documents moved into
//! `search.db`, and the scenario that produced them.
//!
//! `tests/fixtures/forum-search.json` was recorded from this scenario with the
//! route's previous implementation, which ranked `_vapor_vec_index` and
//! `_vapor_search_fts` inside `vapor.db`. Every write path that adds, replaces, or
//! removes a search document runs here once: local and synced posts, questions,
//! answers, decisions, session records, media, and a model embedding. Generated
//! ids carry wall-clock stamps, so both sides replace each with a label before
//! comparing.
use serde_json::{Value, json};
use vapor_proto::{ForumDecisionStatus, ForumQuestionAudience, HlcStamp, SyncChange, TaskRecord};
use vapor_store::VaporStore;

pub(crate) const REMOTE_DEVICE: &str = "00000000000000aa";

/// One request to the route: project, query, whether the query carries the model
/// vector (`true`) or falls back to the hash vector, and the limit.
pub(crate) const CASES: &[(&str, &str, bool, usize)] = &[
    ("", "source_path", false, 20),
    ("vapor", "relay scrub", false, 20),
    ("vapor", "SQLite sync storage embeddings FTS5", false, 5),
    ("design", "map of the coast", true, 8),
    ("", "envelope events", false, 20),
    ("", "lint failure", false, 20),
    ("", "vapor", false, 3),
    ("", "unshared words", true, 5),
    ("", "Feline", false, 5),
    ("vapor", "nested keys", false, 1),
    // Text that tokenizes to nothing, quotes and FTS5 operators, the largest limit,
    // and a project with no documents.
    ("", "!!!", true, 5),
    ("", "relay\" OR \"coast", false, 8),
    ("vapor", "NEAR(relay scrub) title:map -lint", false, 8),
    ("", "relay", false, 100),
    ("nothing-here", "relay", false, 5),
];

pub(crate) fn model_vector() -> ([i8; 256], [u8; 32]) {
    let mut vector = [0i8; 256];
    for (i, v) in vector.iter_mut().enumerate() {
        *v = ((i * 37) % 255) as i8;
    }
    (vector, [0x5a; 32])
}

fn remote(table: &str, pk: &str, seq: i64, envelope: Value) -> SyncChange {
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "plugin:forum", "table": table, "pk": pk, "op": "upsert",
        "hlc": HlcStamp::format(1_765_000_050_000 + seq as u64, 0, REMOTE_DEVICE), "fence": 0,
        "envelope": envelope,
    }))
    .unwrap()
}

/// Writes the scenario and returns every generated id with its label. `step` runs
/// after each write, so a follower can apply the change log between them.
pub(crate) fn scenario(db: &VaporStore, step: &mut dyn FnMut()) -> Vec<(String, String)> {
    let mut ids = Vec::new();
    let mut label = |id: &str, name: &str| ids.push((id.to_owned(), format!("<{name}>")));

    let (relay, first) = db
        .forum_post(
            "vapor",
            None,
            "Relay redaction for trail routes",
            "agent-1",
            "Fixed the relay scrub so source_path is removed at any depth; added a fixture.",
            100,
        )
        .unwrap();
    label(&relay.id, "thread-relay");
    label(&first.id, "post-relay-1");
    step();
    let (_, reply) = db
        .forum_post(
            "vapor",
            Some(&relay.id),
            "",
            "agent-2",
            "Reviewed the scrub. Nested keys under source_path need their own test.",
            101,
        )
        .unwrap();
    label(&reply.id, "post-relay-2");
    step();
    let (sync, sync_post) = db
        .forum_post(
            "vapor",
            None,
            "SQLite sync storage strategy",
            "agent-1",
            "Exploring WAL triggers and outbox compaction for D1 sync",
            102,
        )
        .unwrap();
    label(&sync.id, "thread-sync");
    label(&sync_post.id, "post-sync-1");
    step();
    let (coast, coast_post) = db
        .forum_post(
            "design",
            None,
            "Coastline map",
            "owner",
            "The map of the coast uses the new tiles.",
            103,
        )
        .unwrap();
    label(&coast.id, "thread-coast");
    label(&coast_post.id, "post-coast-1");
    step();
    let (cats, cat_post) = db
        .forum_post("demo", None, "Feline", "owner", "The kitten rests.", 104)
        .unwrap();
    label(&cats.id, "thread-cats");
    label(&cat_post.id, "post-cats-1");

    step();
    let asked = db
        .forum_ask_question(
            "vapor",
            ForumQuestionAudience::Owner,
            "agent-2",
            "SQLite sync storage strategy for embeddings?",
            105,
        )
        .unwrap();
    label(&asked.id, "question-sync");
    step();
    let (_, kept) = db
        .forum_answer_question(
            &asked.id,
            "owner",
            "Keep FTS5 and int8 embeddings local in SQLite; never sync shadow FTS5 tables.",
            true,
            110,
        )
        .unwrap();
    label(&kept.unwrap().id, "decision-kept");
    step();
    let open = db
        .forum_ask_question(
            "vapor",
            ForumQuestionAudience::Agent,
            "agent-3",
            "Should the relay strip source_path on v1 routes too?",
            111,
        )
        .unwrap();
    label(&open.id, "question-open");
    step();
    let proposed = db
        .forum_decide(
            "vapor",
            "Flat event envelopes",
            "Events carry a flat envelope with refs and a subject.",
            ForumDecisionStatus::Proposed,
            "agent-1",
            112,
        )
        .unwrap();
    label(&proposed.id, "decision-proposed");

    // Session records: one written twice, one removed.
    const V1: &str = include_str!("../../vapor-proto/fixtures/v1.json");
    let fixtures: Value = serde_json::from_str(V1).unwrap();
    let mut task: TaskRecord = serde_json::from_value(fixtures["task_record"].clone()).unwrap();
    step();
    db.upsert_task(&task).unwrap();
    task.headline = "Lint failure fixed in the http router".into();
    task.updated_at_secs += 60;
    step();
    db.upsert_task(&task).unwrap();
    let mut gone = task.clone();
    gone.id = "task-02".into();
    gone.title = "drop-me".into();
    gone.prompt = "remove the lint exception".into();
    step();
    db.upsert_task(&gone).unwrap();
    step();
    assert!(db.remove_task("task-02", 1_765_000_300).unwrap());

    // Rows another device wrote, applied through sync.
    let thread = format!(
        "thr-{}",
        HlcStamp::format(1_765_000_040_000, 0, REMOTE_DEVICE).0
    );
    let post = format!(
        "post-{}",
        HlcStamp::format(1_765_000_041_000, 0, REMOTE_DEVICE).0
    );
    let decision = format!(
        "dec-{}",
        HlcStamp::format(1_765_000_042_000, 0, REMOTE_DEVICE).0
    );
    label(&thread, "thread-remote");
    label(&post, "post-remote");
    label(&decision, "decision-remote");
    let changes = [
        remote(
            "threads",
            &thread,
            1,
            json!({"id": thread, "project": "vapor", "title": "Event log retention",
                "status": "open", "created_by": "agent-9", "created_at_secs": 120, "updated_at_secs": 120}),
        ),
        remote(
            "posts",
            &post,
            2,
            json!({"id": post, "thread_id": thread, "project": "vapor", "author": "agent-9",
                "body": "Retention keeps the newest state event of each subject.", "created_at_secs": 121}),
        ),
        remote(
            "decisions",
            &decision,
            3,
            json!({"id": decision, "project": "vapor", "title": "Keep relay scrub at every depth",
                "summary": "The relay removes source_path wherever it appears.", "status": "kept",
                "author": "agent-9", "created_at_secs": 122, "updated_at_secs": 122}),
        ),
    ];
    step();
    db.apply_remote_changes(&changes, 1_765_000_100_000)
        .unwrap();

    // A media document and one model embedding.
    step();
    let (vector, bits) = model_vector();
    step();
    db.index_local_media("sample", "image", "design", "coast.png", &vector, &bits)
        .unwrap();
    step();
    let pending = db.pending_embeddings(None, 32).unwrap();
    step();
    let (hash, _) = pending
        .iter()
        .find(|(_, text)| text.starts_with("Coastline map"))
        .unwrap();
    step();
    db.store_local_embedding(hash, &vector, &bits).unwrap();
    step();
    ids
}

/// Replaces every generated id with its label, longest first.
pub(crate) fn normalize(body: &str, ids: &[(String, String)]) -> String {
    let mut ids: Vec<&(String, String)> = ids.iter().collect();
    ids.sort_by_key(|(id, _)| std::cmp::Reverse(id.len()));
    let mut out = body.to_owned();
    for (id, name) in ids {
        out = out.replace(id.as_str(), name);
    }
    out
}

pub(crate) fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/forum-search.json")
}

/// Renders every case as the route's body bytes and as `vapor search` prints them.
pub(crate) fn render(
    ids: &[(String, String)],
    mut body: impl FnMut(&str, &str, bool, usize) -> Vec<u8>,
) -> String {
    let cases: Vec<Value> = CASES
        .iter()
        .map(|&(project, q, model, limit)| {
            let bytes = body(project, q, model, limit);
            let wire = normalize(std::str::from_utf8(&bytes).unwrap(), ids);
            let parsed: Value = serde_json::from_slice(&bytes).unwrap();
            let cli = normalize(&serde_json::to_string_pretty(&parsed).unwrap(), ids);
            json!({"project": project, "q": q, "model_vector": model, "limit": limit,
                "body": wire, "cli": cli})
        })
        .collect();
    let mut out = serde_json::to_string_pretty(&cases).unwrap();
    out.push('\n');
    out
}
