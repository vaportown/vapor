// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_proto::search::{DataClass, DocKind, SearchQuery, VectorCoverage};
use vapor_proto::{ForumDecisionStatus, ForumQuestionAudience, HlcStamp, SyncChange};

/// An in-memory store that keeps the change log, as the daemon's does.
fn store(device: &str) -> VaporStore {
    let db = VaporStore::open_in_memory(device).unwrap();
    db.enable_search_log().unwrap();
    db
}

fn store_with_posts(device: &str) -> VaporStore {
    let db = store(device);
    db.forum_post(
        "vapor",
        None,
        "Relay redaction",
        "agent-1",
        "Fixed the relay scrub so source_path is removed at any depth.",
        100,
    )
    .unwrap();
    db.forum_post(
        "design",
        None,
        "Coastline map",
        "owner",
        "The map of the coast uses new tiles.",
        101,
    )
    .unwrap();
    db
}

fn ids(index: &SearchIndex, q: &str) -> Vec<String> {
    index
        .forum_search(None, q, None, 20)
        .unwrap()
        .into_iter()
        .map(|h| h.doc_id)
        .collect()
}

/// Applies everything the store holds, seeding if needed, as upkeep does.
fn follow(index: &mut SearchIndex, db: &VaporStore) -> SyncProgress {
    let progress = index
        .sync(db, None, usize::MAX, None, true, &|| false)
        .unwrap();
    assert!(progress.current && !progress.seeding);
    progress
}

fn synced(db: &VaporStore) -> SearchIndex {
    let mut index = SearchIndex::open_in_memory().unwrap();
    follow(&mut index, db);
    index
}

/// Everything the index holds, in a form two indexes can be compared by.
fn snapshot(index: &SearchIndex) -> Vec<String> {
    // A scan without MATCH can read only the external content. Compare the
    // index itself with the source rows as well, including after deletions.
    index
        .conn
        .exec_batch("INSERT INTO legacy_fts(legacy_fts, rank) VALUES('integrity-check', 1)")
        .unwrap();
    let mut out = Vec::new();
    for sql in [
        "SELECT rowid, doc_id, kind, project, title, body FROM legacy_fts ORDER BY rowid",
        "SELECT doc, kind, host, class, project, at_ms, title, text, ident, kept, source,
                source_kind, source_rowid, source_version FROM docs ORDER BY doc",
        "SELECT d.doc, f.key, f.value FROM facts f JOIN docs d ON d.id = f.doc ORDER BY 1, 2, 3",
        "SELECT d.doc, v.model, hex(v.bits), hex(v.i8) FROM vecs v JOIN docs d ON d.id = v.doc ORDER BY 1",
    ] {
        for row in index.conn.query(sql, &[]).unwrap() {
            out.push(format!("{:?}", row.0));
        }
    }
    out
}

/// Reads through a handle that has been brought current by upkeep first.
fn read_current<T>(
    handle: &SearchHandle,
    db: &VaporStore,
    f: impl Fn(&SearchIndex) -> Result<T, SearchError>,
) -> T {
    handle
        .refresh(db, Duration::from_secs(5), &|| false)
        .unwrap();
    let (value, current) = handle.read(db, READ_BUDGET, f).unwrap();
    assert!(current);
    value
}

#[test]
fn fts5_and_the_trigram_tokenizer_come_from_the_linked_sqlite() {
    let index = SearchIndex::open_in_memory().unwrap();
    let version = index.conn.query("SELECT sqlite_version()", &[]).unwrap()[0].get_string(0);
    assert_eq!(
        index.features(),
        Features {
            lexical: true,
            trigram: true,
            legacy: true
        },
        "SQLite {version}"
    );
}

// spec[verify search.index.derived+2]
// spec[verify search.cli.old-form]
#[test]
fn forum_search_reuses_document_text_and_keeps_older_indexes_readable() {
    let db = store_with_posts("text");
    let mut compact = synced(&db);
    let stores_a_second_copy = |index: &SearchIndex| {
        !index
            .conn
            .query(
                "SELECT 1 FROM sqlite_master WHERE name='legacy_fts_content'",
                &[],
            )
            .unwrap()
            .is_empty()
    };
    assert!(!stores_a_second_copy(&compact));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    seed_old_index(&path, &db);
    let mut old = SearchIndex::open(&path).unwrap();
    assert!(stores_a_second_copy(&old));
    assert_eq!(snapshot(&old), snapshot(&compact));
    for body in ["coast and relay", "relay only"] {
        db.index_document("memo", "post", "design", "Map", body, false)
            .unwrap();
        follow(&mut old, &db);
        follow(&mut compact, &db);
        assert_eq!(snapshot(&old), snapshot(&compact));
        for project in [None, Some("design")] {
            assert_eq!(
                old.forum_search(project, "coast", None, 10).unwrap(),
                compact.forum_search(project, "coast", None, 10).unwrap()
            );
        }
    }
}

fn seed_old_index(path: &Path, db: &VaporStore) {
    let mut old = SearchIndex::open(path).unwrap();
    old.conn
        .exec_batch(
            "DROP TABLE legacy_fts;
             DROP VIEW IF EXISTS legacy_content;
             CREATE VIRTUAL TABLE legacy_fts USING fts5(
               doc_id UNINDEXED, kind UNINDEXED, project, title, body);",
        )
        .unwrap();
    follow(&mut old, db);
}

// spec[verify search.index.derived+2]
#[test]
fn opening_a_busy_old_index_keeps_ranking_updates_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    let db = store_with_posts("busy");
    seed_old_index(&path, &db);
    let writer = SqliteConn::open_file(&path).unwrap();
    let reader = SqliteConn::open_file(&path).unwrap();
    reader.set_busy_timeout(Duration::ZERO).unwrap();
    writer.exec_batch("BEGIN IMMEDIATE").unwrap();
    let features = create(&reader).unwrap();
    writer.exec_batch("ROLLBACK").unwrap();
    // A handle with legacy disabled could advance the log without replacing
    // old postings. Reopening it later would leave those stale terms in place.
    assert!(features.legacy);
    assert!(
        reader
            .query(
                "SELECT 1 FROM sqlite_master WHERE name='legacy_content'",
                &[]
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_busy_setup_cannot_disable_an_available_ranking_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    let writer = SearchIndex::open(&path).unwrap();
    writer
        .conn
        .exec_batch("DROP TABLE legacy_fts; DROP VIEW legacy_content; BEGIN IMMEDIATE")
        .unwrap();
    let reader = SqliteConn::open_file(&path).unwrap();
    reader.set_busy_timeout(Duration::ZERO).unwrap();
    assert!(matches!(create(&reader), Err(SearchError::Index(_))));
    writer.conn.exec_batch("ROLLBACK").unwrap();
    assert!(create(&reader).unwrap().legacy);
}

#[test]
fn adding_the_ranking_index_after_seeding_includes_earlier_posts() {
    let db = store_with_posts("late");
    let index = synced(&db);
    let before = snapshot(&index);
    index
        .conn
        .exec_batch("DROP TABLE legacy_fts; DROP VIEW legacy_content")
        .unwrap();
    assert!(create(&index.conn).unwrap().legacy);
    assert_eq!(snapshot(&index), before);
}

// spec[verify search.index.derived+2]
// spec[verify search.index.local]
#[test]
fn the_log_carries_every_change_and_a_gap_in_it_rebuilds() {
    let db = store_with_posts("follow");
    let mut index = synced(&db);
    assert_eq!(ids(&index, "relay").len(), 1);

    let question = db
        .forum_ask_question(
            "vapor",
            ForumQuestionAudience::Owner,
            "agent-2",
            "Should relay strip paths?",
            110,
        )
        .unwrap();
    db.forum_answer_question(&question.id, "owner", "Yes, at any depth.", true, 111)
        .unwrap();
    let decision = db
        .forum_decide(
            "vapor",
            "Relay envelope",
            "Relay keeps envelopes flat.",
            ForumDecisionStatus::Proposed,
            "agent-1",
            112,
        )
        .unwrap();
    let posts = |index: &SearchIndex| index.counts().unwrap()[0].clone();
    follow(&mut index, &db);
    assert_eq!(posts(&index), ("post".to_owned(), 5));
    let state = |index: &SearchIndex| {
        index
            .conn
            .query(
                "SELECT f.value FROM facts f JOIN docs d ON d.id = f.doc
                 WHERE d.doc LIKE 'post/' || ?1 || '@%' AND f.key = 'state'",
                &[decision.id.as_str().into()],
            )
            .unwrap()[0]
            .get_string(0)
    };
    assert_eq!(state(&index), "proposed");

    // A status change alone rewrites no text, and still reaches the document's facts.
    let mut retired = serde_json::to_value(&decision).unwrap();
    retired["status"] = json!("retired");
    let retire: SyncChange = serde_json::from_value(json!({
        "serverSeq": 8, "namespace": "plugin:forum", "table": "decisions", "pk": decision.id,
        "op": "upsert", "hlc": HlcStamp::format(9_999_999_998_000, 0, "00000000000000aa"),
        "fence": 0, "envelope": retired,
    }))
    .unwrap();
    db.apply_remote_changes(&[retire], 9_999_999_998_000)
        .unwrap();
    follow(&mut index, &db);
    assert_eq!(state(&index), "retired");

    // Removal through sync takes the document out.
    let removal: SyncChange = serde_json::from_value(json!({
        "serverSeq": 9, "namespace": "plugin:forum", "table": "questions", "pk": question.id,
        "op": "delete", "hlc": HlcStamp::format(9_999_999_999_000, 0, "00000000000000aa"), "fence": 0,
    }))
    .unwrap();
    db.apply_remote_changes(&[removal], 9_999_999_999_000)
        .unwrap();
    follow(&mut index, &db);
    assert_eq!(posts(&index), ("post".to_owned(), 4));

    // Rebuilt from nothing, the index holds the same documents.
    assert_eq!(ids(&synced(&db), "relay"), ids(&index, "relay"));

    // A log pruned past the cursor cannot be followed: the index starts again.
    db.index_document("extra", "post", "vapor", "Relay extra", "relay", false)
        .unwrap();
    let head = db.search_log_bounds(None).unwrap().head;
    db.prune_search_log(head, None).unwrap();
    follow(&mut index, &db);
    assert!(ids(&index, "relay").contains(&"extra".to_owned()));

    // Indexing never writes sync state, and search.db has no outbox.
    let outbox = db.outbox_len().unwrap();
    index.reset().unwrap();
    follow(&mut index, &db);
    assert_eq!(db.outbox_len().unwrap(), outbox);
    let tables: Vec<String> = index
        .conn
        .query("SELECT name FROM sqlite_master", &[])
        .unwrap()
        .iter()
        .map(|r| r.get_string(0))
        .collect();
    assert!(!tables.iter().any(|t| t.contains("outbox")), "{tables:?}");
}

#[test]
fn background_steps_seed_in_batches_and_prune_what_the_index_holds() {
    let db = store("batches");
    for i in 0..6 {
        db.index_document(&format!("d{i}"), "post", "p", "Title", "body words", false)
            .unwrap();
    }
    let handle = SearchHandle::new(None);
    handle.with_index(|index| index.batch = 2);
    let stopped = handle
        .refresh(&db, Duration::from_millis(50), &|| true)
        .unwrap();
    assert!(stopped.seeding && !stopped.current);
    let done = handle
        .refresh(&db, Duration::from_millis(50), &|| false)
        .unwrap();
    assert!(done.current && !done.seeding);
    let bounds = db.search_log_bounds(None).unwrap();
    assert_eq!(bounds.pruned_through, done.cursor);
    let count = read_current(&handle, &db, |index| {
        Ok(index.counts()?.iter().map(|c| c.1).sum::<u64>())
    });
    assert_eq!(count, 6);
}

#[test]
fn model_vectors_score_only_against_their_own_model_and_stale_results_are_not_reused() {
    let store = store("search-test");
    store
        .index_document("one", "post", "demo", "Feline", "The kitten rests.", false)
        .unwrap();
    store
        .index_document(
            "two",
            "post",
            "demo",
            "Rail",
            "A steel freight train.",
            false,
        )
        .unwrap();
    let original = store.pending_embeddings(Some("demo"), 8).unwrap();
    assert_eq!(original.len(), 2);
    store
        .index_document("one", "post", "demo", "Feline", "The cat is asleep.", false)
        .unwrap();
    let mut v = [0i8; 256];
    v[0] = 127;
    let bits = [0x55u8; 32];
    store
        .store_local_embedding(&original[0].0, &v, &bits)
        .unwrap();
    assert_eq!(store.pending_embeddings(Some("demo"), 8).unwrap().len(), 2);
    let selected = store.pending_embeddings(Some("demo"), 1).unwrap();
    store
        .store_local_embedding(&selected[0].0, &v, &bits)
        .unwrap();
    store
        .index_document("one", "post", "demo", "Feline", "The cat is asleep.", false)
        .unwrap();
    assert_eq!(store.pending_embeddings(Some("demo"), 8).unwrap().len(), 1);
    let index = synced(&store);
    let hits = index
        .forum_search(Some("demo"), "unshared words", Some((&v, &bits)), 5)
        .unwrap();
    assert_eq!(
        hits.iter().map(|h| h.doc_id.as_str()).collect::<Vec<_>>(),
        vec!["one"]
    );
    // Once upgraded, the document still takes part in offline FTS.
    assert_eq!(
        index.forum_search(Some("demo"), "Feline", None, 5).unwrap()[0].doc_id,
        "one"
    );
}

#[test]
fn a_kept_decision_ranks_first() {
    let store = store("dev0123456789abc");
    store
        .forum_post(
            "vapor",
            None,
            "SQLite sync storage strategy",
            "agent-1",
            "Exploring WAL triggers and outbox compaction for D1 sync",
            100,
        )
        .unwrap();
    let q = store
        .forum_ask_question(
            "vapor",
            ForumQuestionAudience::Owner,
            "agent-2",
            "SQLite sync storage strategy for embeddings?",
            105,
        )
        .unwrap();
    store
        .forum_answer_question(
            &q.id,
            "owner",
            "Keep FTS5 and int8 embeddings local in SQLite; never sync shadow FTS5 tables to D1.",
            true,
            110,
        )
        .unwrap();
    let hits = synced(&store)
        .forum_search(
            Some("vapor"),
            "SQLite sync storage embeddings FTS5",
            None,
            5,
        )
        .unwrap();
    assert!(hits[0].kept_decision_boosted);
    assert_eq!(hits[0].kind, "forum_decision");
}

// spec[verify search.document.host-qualified]
// spec[verify search.index.lexical]
// spec[verify search.query.class-and-partial]
#[test]
fn a_query_matches_words_and_identifier_substrings_with_host_qualified_ids() {
    let a = store_with_posts("host-a");
    let index_a = synced(&a);
    let now = 1_765_000_000_000;
    let page = index_a
        .query(&SearchQuery::new("relay"), None, now, "host-a")
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    let hit = &page.hits[0];
    assert_eq!(hit.kind, DocKind::Post);
    assert_eq!(hit.class, DataClass::Forum);
    assert_eq!(hit.score.ranking, "ranking.v1");
    assert_eq!(hit.score.ranks.lexical, Some(1));
    assert_eq!(hit.facts["author"], ["agent-1"]);
    let device_a = a.device_id();
    assert!(hit.doc.ends_with(&format!("@{device_a}")), "{}", hit.doc);
    assert_eq!(hit.doc, format!("{}@{device_a}", hit.reference));
    assert_eq!(page.class, DataClass::Derived);
    assert_eq!(hit.facts["host"], std::slice::from_ref(&device_a));
    assert_eq!(page.coverage.vector, VectorCoverage::None);
    assert!(page.partial, "vectors were asked for and not used");

    // A piece of an identifier matches without a word boundary.
    let page = index_a
        .query(&SearchQuery::new("rce_pa"), None, now, "host-a")
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    assert!(page.hits[0].why.contains(&"ident".to_owned()));

    // Filters: by author, and by kind (records and media are never results).
    let mut by_owner = SearchQuery::new("map relay");
    by_owner.filters.author = vec!["owner".into()];
    let page = index_a.query(&by_owner, None, now, "host-a").unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].title, "Coastline map");
    let mut sessions = SearchQuery::new("relay");
    sessions.filters.kind = vec![DocKind::Session];
    assert!(
        index_a
            .query(&sessions, None, now, "host-a")
            .unwrap()
            .hits
            .is_empty()
    );

    // The same post, synced to another device, has the same id there.
    let b = store("host-b");
    let snapshot = a.forum_snapshot("vapor").unwrap();
    let post = &snapshot.posts[0];
    let thread = &snapshot.threads[0];
    let change = |seq: i64, table: &str, pk: &str, envelope: serde_json::Value| -> SyncChange {
        serde_json::from_value(
            json!({"serverSeq": seq, "namespace": "plugin:forum", "table": table,
            "pk": pk, "op": "upsert", "hlc": HlcStamp::format(1_765_000_000_000, 0, &device_a),
            "fence": 0, "envelope": envelope}),
        )
        .unwrap()
    };
    b.apply_remote_changes(
        &[
            change(
                1,
                "threads",
                &thread.id,
                serde_json::to_value(thread).unwrap(),
            ),
            change(2, "posts", &post.id, serde_json::to_value(post).unwrap()),
        ],
        1_765_000_000_000,
    )
    .unwrap();
    let on_b = synced(&b)
        .query(&SearchQuery::new("relay"), None, now, "host-b")
        .unwrap();
    assert_eq!(on_b.hits[0].doc, hit.doc);
    assert_eq!(on_b.hits[0].host, device_a);
}

#[test]
fn a_cursor_must_leave_room_for_the_page_and_its_sql_limits() {
    let index = SearchIndex::open_in_memory().unwrap();
    let mut query = SearchQuery::new("relay");
    for cursor in [usize::MAX.to_string(), i64::MAX.to_string()] {
        query.cursor = Some(cursor);
        assert!(matches!(
            index.query(&query, None, 0, "host"),
            Err(SearchError::Invalid(_))
        ));
    }
    query.cursor = Some("100".into());
    assert!(
        index
            .query(&query, None, 0, "host")
            .unwrap()
            .hits
            .is_empty()
    );
}

// spec[verify search.query.mergeable]
// spec[verify search.rank.fused]
#[test]
fn a_query_vector_adds_ranks_and_names_its_model() {
    let db = store_with_posts("vectors");
    let source = db.pending_embeddings(None, 8).unwrap();
    let mut v = [0i8; 256];
    v[3] = 90;
    v[255] = i8::MIN;
    let bits = [0x0fu8; 32];
    for (hash, _) in &source {
        db.store_local_embedding(hash, &v, &bits).unwrap();
    }
    let index = synced(&db);
    let page = index
        .query(
            &SearchQuery::new("tiles"),
            Some(QueryVector {
                model: legacy::SERVICE_MODEL,
                int8: &v,
                bits: &bits,
            }),
            0,
            "vectors",
        )
        .unwrap();
    assert!(!page.partial);
    assert_eq!(page.coverage.vector, VectorCoverage::Used);
    assert_eq!(page.hits.len(), 2);
    let top = &page.hits[0];
    assert_eq!(top.title, "Coastline map");
    assert_eq!(top.score.ranks.lexical, Some(1));
    assert_eq!(
        top.score.cosine,
        Some(vector::cosine_similarity_int8(&v, &v))
    );
    assert!(page.hits.iter().all(|h| h.score.ranks.vector.is_some()));
    assert_eq!(top.score.embed_model.as_deref(), Some("embeddinggemma-2"));
    let mut bad = SearchQuery::new("x");
    bad.v = 2;
    assert!(index.query(&bad, None, 0, "vectors").is_err());
}

// spec[verify search.rank.fused]
#[test]
fn malformed_embeddings_do_not_take_a_place_in_the_vector_pool() {
    let index = SearchIndex::open_in_memory().unwrap();
    let mut query = SearchQuery::new("tiles");
    query.limit = 1;
    query.retrievers = vec![vapor_proto::search::Retriever::Vector];
    // Enough short vectors to fill the pool, all closer than the sole
    // valid one. Include a vector with a malformed bit mask as well.
    let n = ranking::RANKING_V1.vector_pool(query.limit as usize) * 2 + 2;
    index
        .conn
        .execute(
            "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i < ?1)
             INSERT INTO docs(id, doc, kind, host, class, project, at_ms, title, text, ident, basis)
             SELECT i, 'post/' || i || '@host', 'post', 'host', 'derived', '', 0, '', '', '', '' FROM ids",
            &[(n as i64).into()],
        )
        .unwrap();
    index
        .conn
        .execute(
            "INSERT INTO vecs(doc, model, bits, i8)
             SELECT id, ?1, CASE WHEN id = ?2 THEN ?3 WHEN id = ?2-1 THEN zeroblob(33) ELSE zeroblob(32) END,
                    CASE WHEN id >= ?2-1 THEN ?4 ELSE zeroblob(255) END FROM docs",
            &[SERVICE_MODEL.into(), (n as i64).into(), SqlVal::Blob(vec![255; 32]), SqlVal::Blob(vec![128; 256])],
        )
        .unwrap();
    let vector = QueryVector {
        model: SERVICE_MODEL,
        int8: &[-128; 256],
        bits: &[0; 32],
    };
    let page = index.query(&query, Some(vector), 0, "host").unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].doc, format!("post/{n}@host"));
    assert_eq!(page.next, None);
}

/// A document rewritten while it is the newest row gets its rowid back in
/// `_vapor_vec_index`; its new text must still reach the index.
#[test]
fn a_rewrite_of_the_newest_document_reaches_the_index() {
    let db = store_with_posts("rewrite");
    db.index_document("b", "post", "vapor", "Title", "other body", false)
        .unwrap();
    let mut index = synced(&db);
    db.index_document("b", "post", "vapor", "Title", "newword body", true)
        .unwrap();
    follow(&mut index, &db);
    let rebuilt = synced(&db);
    for q in ["newword", "other", "body"] {
        assert_eq!(
            index.forum_search(None, q, None, 5).unwrap(),
            rebuilt.forum_search(None, q, None, 5).unwrap(),
            "{q}"
        );
    }
    let top = &index.forum_search(None, "newword", None, 5).unwrap()[0];
    assert!(top.snippet.contains("newword") && top.kept_decision_boosted);
}

/// Search-log writes for the property test, small enough that ids and words collide.
#[derive(Debug, Clone)]
enum Write {
    Post {
        n: u8,
        words: Vec<u8>,
        kept: bool,
    },
    Record {
        n: u8,
        words: Vec<u8>,
    },
    RemoveRecord {
        n: u8,
    },
    Embed,
    Follow,
    /// Follows, and after its first batch writes `n` more changes, enough to trim the
    /// log past where that follow stands.
    FollowWithBurst {
        n: u8,
    },
}

const WORDS: [&str; 6] = ["relay", "scrub", "source_path", "tiles", "coast", "lint"];

fn text(words: &[u8]) -> String {
    words
        .iter()
        .map(|w| WORDS[*w as usize % WORDS.len()])
        .collect::<Vec<_>>()
        .join(" ")
}

fn write_strategy() -> impl proptest::strategy::Strategy<Value = Write> {
    use proptest::prelude::*;
    let words = || proptest::collection::vec(0u8..6, 1..4);
    prop_oneof![
        (0u8..4, words(), any::<bool>()).prop_map(|(n, words, kept)| Write::Post {
            n,
            words,
            kept
        }),
        (0u8..3, words()).prop_map(|(n, words)| Write::Record { n, words }),
        (0u8..3).prop_map(|n| Write::RemoveRecord { n }),
        Just(Write::Embed),
        Just(Write::Follow),
        (8u8..24).prop_map(|n| Write::FollowWithBurst { n }),
    ]
}

/// `PROPTEST_CASES` when it is set, otherwise `default`: the workspace run keeps a
/// few cases, and a longer run can ask for more. Seeds that found a bug are pinned in
/// `proptest-regressions` and run first either way.
fn cases(default: u32) -> proptest::prelude::ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default);
    proptest::prelude::ProptestConfig::with_cases(cases)
}

proptest::proptest! {
    #![proptest_config(cases(8))]

    /// Any run of writes, rewrites, removals, and embeddings, followed in batches of
    /// two at arbitrary points, leaves the index holding exactly what a rebuild from
    /// nothing holds.
    #[test]
    fn following_the_log_equals_a_rebuild(writes in proptest::collection::vec(write_strategy(), 1..24)) {
        const V1: &str = include_str!("../../vapor-proto/fixtures/v1.json");
        let fixtures: serde_json::Value = serde_json::from_str(V1).unwrap();
        let record: vapor_proto::TaskRecord =
            serde_json::from_value(fixtures["task_record"].clone()).unwrap();
        // A small cap, so the log is trimmed often, between follows and inside one.
        let db = VaporStore::open_in_memory("property").unwrap();
        db.enable_search_log_capped(8, 2).unwrap();
        let mut index = SearchIndex::open_in_memory().unwrap();
        index.batch = 2;
        follow(&mut index, &db);
        for write in &writes {
            match write {
                Write::Post { n, words, kept } => db
                    .index_document(&format!("forum_post:p{n}"), "forum_post", "vapor", "Post", &text(words), *kept)
                    .unwrap(),
                Write::Record { n, words } => {
                    let mut r = record.clone();
                    r.id = format!("t{n}");
                    r.headline = text(words);
                    r.updated_at_secs += u64::from(*n);
                    db.upsert_task(&r).unwrap();
                }
                Write::RemoveRecord { n } => {
                    db.remove_task(&format!("t{n}"), 1_765_000_300).unwrap();
                }
                Write::Embed => {
                    if let Some((hash, _)) = db.pending_embeddings(None, 1).unwrap().first() {
                        db.store_local_embedding(hash, &[7i8; 256], &[0x33u8; 32]).unwrap();
                    }
                }
                Write::Follow => {
                    follow(&mut index, &db);
                }
                Write::FollowWithBurst { n } => {
                    follow_with_burst(&mut index, &db, *n);
                }
            }
        }
        follow(&mut index, &db);
        proptest::prop_assert_eq!(snapshot(&index), snapshot(&synced(&db)));
    }
}

proptest::proptest! {
    #![proptest_config(cases(16))]

    /// Any text is a valid query to both searches: words are quoted, never parsed.
    #[test]
    fn any_text_is_a_valid_query(text in "\\PC{0,40}") {
        thread_local! {
            static INDEX: SearchIndex = synced(&store_with_posts("any"));
        }
        INDEX.with(|index| {
            proptest::prop_assert!(index.query(&SearchQuery::new(text.clone()), None, 0, "any").is_ok());
            proptest::prop_assert!(index.forum_search(None, &text, None, 5).is_ok());
            Ok(())
        })?;
    }

}

proptest::proptest! {
    #![proptest_config(cases(32))]

    /// Identifier lists stay bounded, and each word comes from the text.
    #[test]
    fn identifiers_are_bounded(text in "[ a-zA-Z0-9_/.:]{0,400}") {
        let ident = source::identifiers(&text);
        proptest::prop_assert!(ident.len() <= 4 * text.len() + 1);
        let found: Vec<&str> = ident.split(' ').collect();
        proptest::prop_assert!(found.len() <= 64 + 64 * 128);
        for word in ident.split(' ').filter(|w| w.contains(['_', '/', '.', ':'])) {
            proptest::prop_assert!(text.contains(word), "{}", word);
        }
    }

    /// A clock stamp's device is 16 lowercase hex digits or nothing.
    #[test]
    fn a_device_is_sixteen_hex_digits_or_none(stamp in "\\PC{0,40}") {
        if let Some(device) = source::device_of(&stamp) {
            proptest::prop_assert_eq!(device.len(), 16);
            proptest::prop_assert!(device.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        }
    }

    /// A document id splits at its last `@` into the reference and the origin host.
    #[test]
    fn a_document_id_names_its_reference_and_host(n in 0u64..u64::MAX, device in "[0-9a-f]{16}", imported in "[a-z@#/]{1,12}") {
        let mut src = source_row(&format!("forum_post:post-{n:017}-{device}"));
        let doc = source::project(&src, "1111111111111111");
        let (reference, host) = doc.doc.rsplit_once('@').unwrap();
        proptest::prop_assert_eq!(host, device.as_str());
        proptest::prop_assert_eq!(reference, format!("post/post-{n:017}-{device}"));
        src.doc_id = format!("forum_post:{imported}");
        let doc = source::project(&src, "1111111111111111");
        proptest::prop_assert_eq!(doc.doc.rsplit_once('@').unwrap().1, source::UNKNOWN_HOST);
    }
}

/// Follows `db`, writing `n` rewrites of other documents after the first batch.
fn follow_with_burst(index: &mut SearchIndex, db: &VaporStore, n: u8) {
    let burst = std::cell::Cell::new(false);
    index
        .sync(db, None, usize::MAX, None, true, &|| {
            if !burst.replace(true) {
                for i in 0..n {
                    db.index_document(
                        &format!("burst{i}"),
                        "post",
                        "p",
                        "Burst",
                        &format!("burst {i}"),
                        false,
                    )
                    .unwrap();
                }
            }
            false
        })
        .unwrap();
}

// spec[verify search.index.derived+2]
#[test]
fn a_log_trimmed_between_two_batches_of_one_follow_rebuilds() {
    let db = VaporStore::open_in_memory("trim").unwrap();
    db.enable_search_log_capped(16, 4).unwrap();
    let mut index = SearchIndex::open_in_memory().unwrap();
    index.batch = 2;
    follow(&mut index, &db);
    for i in 0..6 {
        db.index_document(&format!("d{i}"), "post", "p", "Title", "relay", false)
            .unwrap();
    }
    // More than the cap is written between the follow's first batch and its second.
    let burst = std::cell::Cell::new(false);
    index
        .sync(&db, None, usize::MAX, None, true, &|| {
            if !burst.replace(true) {
                for i in 0..40 {
                    db.index_document(&format!("e{i}"), "post", "p", "Title", "relay", false)
                        .unwrap();
                }
            }
            false
        })
        .unwrap();
    follow(&mut index, &db);
    assert_eq!(snapshot(&index), snapshot(&synced(&db)));
}

// spec[verify search.index.derived+2]
#[test]
fn a_log_dropped_while_the_store_is_open_never_fails_a_write_and_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vapor.db");
    let db = VaporStore::open(&path, "dropped").unwrap();
    db.enable_search_log().unwrap();
    let (thread, _) = db
        .forum_post("vapor", None, "Relay", "agent-1", "relay scrub", 100)
        .unwrap();
    let mut index = synced(&db);
    let head = db.search_log_bounds(None).unwrap().head;
    db.prune_search_log(head, None).unwrap();
    // Dropped by hand, or by a tool, while the daemon holds the store open.
    SqliteConn::open_file(&path)
        .unwrap()
        .exec_batch("DROP TABLE _vapor_search_log")
        .unwrap();
    db.forum_post("vapor", Some(&thread.id), "", "agent-2", "relay again", 101)
        .unwrap();
    db.index_document("doc-1", "post", "vapor", "Relay doc", "relay", false)
        .unwrap();
    // The log is back under another token: the index starts again and catches up.
    follow(&mut index, &db);
    assert_eq!(snapshot(&index), snapshot(&synced(&db)));
    assert_eq!(ids(&index, "relay").len(), 3);
}

/// Removes a Forum post as a sync from another device does.
fn delete_post(db: &VaporStore, id: &str, seq: u64) {
    let removal: SyncChange = serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "plugin:forum", "table": "posts", "pk": id,
        "op": "delete", "hlc": HlcStamp::format(9_999_999_990_000 + seq, 0, "00000000000000aa"), "fence": 0,
    }))
    .unwrap();
    db.apply_remote_changes(&[removal], 9_999_999_990_000 + seq)
        .unwrap();
}

// spec[verify search.cli.old-form]
#[test]
fn the_old_route_answers_from_the_store_until_the_index_is_current() {
    let db = store("stale");
    let (thread, gone) = db
        .forum_post("vapor", None, "Relay", "agent-1", "relay scrub one", 100)
        .unwrap();
    let handle = SearchHandle::new(None);
    handle.with_index(|index| index.batch = 2);
    let found = |db: &VaporStore| -> Vec<String> {
        handle
            .forum_search(db, None, "relay", None, 20)
            .unwrap()
            .into_iter()
            .map(|h| h.doc_id)
            .collect()
    };
    let post = |body: &str, at: u64| {
        db.forum_post("vapor", Some(&thread.id), "", "agent-2", body, at)
            .unwrap()
            .1
            .id
    };
    // While upkeep has not seeded the index: a new post is found, a deleted one is not.
    let fresh = post("relay scrub two", 101);
    delete_post(&db, &gone.id, 1);
    let seeding = found(&db);
    assert!(
        seeding.contains(&format!("forum_post:{fresh}")),
        "{seeding:?}"
    );
    assert!(
        !seeding.contains(&format!("forum_post:{}", gone.id)),
        "{seeding:?}"
    );
    handle
        .refresh(&db, Duration::from_secs(5), &|| false)
        .unwrap();
    assert_eq!(found(&db), seeding);
    // Further behind than a search may catch up: the same holds.
    for i in 0..(READ_STEPS * 2 + 4) {
        db.index_document(&format!("e{i}"), "post", "other", "Title", "words", false)
            .unwrap();
    }
    let newer = post("relay scrub three", 102);
    delete_post(&db, &fresh, 2);
    let behind = found(&db);
    assert!(
        behind.contains(&format!("forum_post:{newer}")),
        "{behind:?}"
    );
    assert!(
        !behind.contains(&format!("forum_post:{fresh}")),
        "{behind:?}"
    );
    handle
        .refresh(&db, Duration::from_secs(5), &|| false)
        .unwrap();
    assert_eq!(found(&db), behind);
}

fn source_row(doc_id: &str) -> vapor_store::SearchSource {
    vapor_store::SearchSource {
        rowid: 1,
        doc_id: doc_id.into(),
        kind: "forum_post".into(),
        project: "vapor".into(),
        title: "t".into(),
        body: "b".into(),
        kept: false,
        model_id: HASH_MODEL.into(),
        vec_int8: vec![],
        vec_bits: vec![],
        content_sha256: String::new(),
        author: None,
        state: None,
        at_secs: 0,
        hlc: Some("17650000990000000-00000000000000bb".into()),
        host_id: None,
    }
}

#[test]
fn a_search_never_seeds_and_catches_up_only_within_its_budget() {
    let db = store("budget");
    for i in 0..20 {
        db.index_document(&format!("d{i}"), "post", "p", "Title", "relay words", false)
            .unwrap();
    }
    let handle = SearchHandle::new(None);
    handle.with_index(|index| index.batch = 2);
    let count = |index: &SearchIndex| Ok(index.counts()?.iter().map(|c| c.1).sum::<u64>());
    // Before upkeep seeds it, a search answers from an empty index and says so.
    assert_eq!(handle.read(&db, READ_BUDGET, count).unwrap(), (0, false));
    handle
        .refresh(&db, Duration::from_secs(5), &|| false)
        .unwrap();
    assert_eq!(handle.read(&db, READ_BUDGET, count).unwrap(), (20, true));
    // More changes than a search may apply: it applies a few batches and says so.
    for i in 0..(READ_STEPS * 2 + 10) {
        db.index_document(&format!("e{i}"), "post", "p", "Title", "relay words", false)
            .unwrap();
    }
    // Hold elapsed time fixed to exercise the step cap independently of OS
    // scheduling. The next calls expire before and between batches.
    let (seen, current) = handle.read_with_time(&db, || READ_BUDGET, count).unwrap();
    assert!(!current);
    assert_eq!(seen, 20 + (READ_STEPS * 2) as u64);
    // With no time left it applies nothing.
    let (unchanged, current) = handle.read(&db, Duration::ZERO, count).unwrap();
    assert_eq!((unchanged, current), (seen, false));
    // Once the first batch has finished the same stop predicate can end a
    // read before the step cap. Neither scheduling nor disk latency sets it.
    handle.with_index(|index| {
        let result = index
            .sync(&db, Some(READ_BUDGET), READ_STEPS, None, false, &|| true)
            .unwrap();
        assert!(!result.current);
        assert_eq!(count(index).unwrap(), seen + 2);
    });
    // Writes after a search began are left for the next one.
    handle
        .refresh(&db, Duration::from_secs(5), &|| false)
        .unwrap();
    assert!(handle.read(&db, READ_BUDGET, count).unwrap().1);
}

// spec[verify search.index.derived+2]
#[test]
fn search_db_is_owner_only_and_only_corruption_rebuilds_it() {
    for (message, corrupt) in [
        ("database disk image is malformed", true),
        ("file is not a database", true),
        ("search.db is unusable: no cursor", true),
        ("database is locked", false),
        ("disk I/O error", false),
        ("unable to open database file", false),
        ("fts5: syntax error near \"x\"", false),
    ] {
        let sorted = SearchError::from_index(message.into());
        assert_eq!(
            matches!(sorted, SearchError::Corrupt(_)),
            corrupt,
            "{message}"
        );
    }
    let db = store_with_posts("owner-only");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("search.db");
    let read = |handle: &SearchHandle| read_current(handle, &db, |index| Ok(ids(index, "relay")));
    let handle = SearchHandle::new(Some(path.clone()));
    let first = read(&handle);
    assert_eq!(first.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.path().join("state/search.db-wal")), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
    #[cfg(unix)]
    let inode = || std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());
    #[cfg(unix)]
    let before = inode();
    // A request the index refuses is the caller's error: nothing is rebuilt.
    let mut bad = SearchQuery::new("relay");
    bad.cursor = Some("x".into());
    let refused = handle.read(&db, READ_BUDGET, |index| {
        index.query(&bad, None, 0, "errors")
    });
    assert!(
        matches!(refused, Err(SearchError::Invalid(_))),
        "{refused:?}"
    );
    let refused = handle.read(&db, READ_BUDGET, |_| -> Result<(), _> {
        Err(SearchError::Index("fts5: syntax error".into()))
    });
    assert!(matches!(refused, Err(SearchError::Index(_))));
    assert_eq!(read(&handle), first);
    #[cfg(unix)]
    assert_eq!(inode(), before);
    drop(handle);
    // A file this process may not open is left alone.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let opened = SearchIndex::open(&path);
        assert!(
            matches!(opened, Err(SearchError::Index(_))),
            "{:?}",
            opened.err()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(inode(), before);
    }
    // A corrupt, deleted, or other-schema file is made again.
    std::fs::write(&path, b"not a database").unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("state/search.db{suffix}")));
    }
    assert_eq!(read(&SearchHandle::new(Some(path.clone()))), first);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(read(&SearchHandle::new(Some(path.clone()))), first);
    {
        let conn = SqliteConn::open_file(&path).unwrap();
        conn.execute(
            "UPDATE meta SET value = 'search.v0' WHERE key = 'schema'",
            &[],
        )
        .unwrap();
    }
    assert_eq!(read(&SearchHandle::new(Some(path))), first);
    // Only a file named search.db is ever deleted.
    let other = dir.path().join("vapor.db");
    std::fs::write(&other, b"not a database").unwrap();
    assert!(SearchIndex::open(&other).is_err());
    assert!(other.exists());
    // A search.db that is a link is neither opened nor deleted, nor is what it names.
    #[cfg(unix)]
    for (link, name) in [("linked", "search.db"), ("wal", "search.db-wal")] {
        let linked = dir.path().join(link).join("search.db");
        std::fs::create_dir(linked.parent().unwrap()).unwrap();
        let target = dir.path().join(format!("{link}-target"));
        std::fs::write(&target, b"not a database").unwrap();
        std::os::unix::fs::symlink(&target, linked.with_file_name(name)).unwrap();
        let opened = SearchIndex::open(&linked);
        assert!(
            matches!(opened, Err(SearchError::Index(_))),
            "{:?}",
            opened.err()
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"not a database");
        assert!(std::fs::symlink_metadata(linked.with_file_name(name)).is_ok());
    }
}

// spec[verify search.index.fact-match]
#[test]
fn a_forge_reference_or_path_in_the_query_ranks_documents_carrying_that_fact() {
    let index = SearchIndex::open_in_memory().unwrap();
    let doc = |n: u32, facts: &[(&str, &str)]| Document {
        doc: format!("trail/tr_{n}#ev_1@00000000000000aa"),
        kind: "turn".into(),
        parent: None,
        host: "00000000000000aa".into(),
        class: DataClass::Derived,
        project: "vapor".into(),
        at_ms: u64::from(n),
        title: format!("Turn {n}"),
        text: "Changed the relay.".into(),
        facts: facts
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        vector: None,
    };
    index
        .index_documents(&[
            doc(1, &[("forge", "github.com/vaportown/vapor/pull/108")]),
            doc(2, &[("path", "crates/vapord/src/relay.rs")]),
            doc(3, &[("model", "opus")]),
        ])
        .unwrap();
    let page = index
        .query(
            &SearchQuery::new("what changed in github.com/vaportown/vapor/pull/108"),
            None,
            0,
            "aa",
        )
        .unwrap();
    let fact_hits: Vec<&str> = page
        .hits
        .iter()
        .filter(|h| h.score.ranks.facts.is_some())
        .map(|h| h.title.as_str())
        .collect();
    assert_eq!(fact_hits, ["Turn 1"]);
    assert_eq!(page.hits[0].title, "Turn 1");
    assert!(page.hits[0].why.contains(&"fact:forge".to_owned()));
    let page = index
        .query(
            &SearchQuery::new("crates/vapord/src/relay.rs"),
            None,
            0,
            "aa",
        )
        .unwrap();
    assert_eq!(page.hits[0].title, "Turn 2");
    assert_eq!(page.hits[0].score.ranks.facts, Some(1));
    // A plain word never reaches the fact list, even one that is a fact's value.
    let page = index
        .query(&SearchQuery::new("opus relay"), None, 0, "aa")
        .unwrap();
    assert!(page.hits.iter().all(|h| h.score.ranks.facts.is_none()));
}

// spec[verify search.index.derived+2]
// spec[verify search.memory.excluded]
#[test]
fn field_memory_stays_out_of_search_db_and_prompt_history_stays_isolated() {
    use vapor_proto::field_memory::{MemoryBody, MemoryEdge, MemorySource, MemoryWrite, Relation};
    let dir = tempfile::tempdir().unwrap();
    let vapor_db = dir.path().join("vapor.db");
    let search_db = dir.path().join("search.db");
    let history_db = history::path(&vapor_db);
    assert_eq!(history_db, dir.path().join("prompt-history/search.db"));
    assert_ne!(history_db, search_db);

    let db = VaporStore::open(&vapor_db, "derived-only").unwrap();
    db.enable_search_log().unwrap();
    db.forum_post(
        "vapor",
        None,
        "Personal note",
        "owner",
        "Derived Forum search stays separate.",
        100,
    )
    .unwrap();
    db.write_field_memory(
        "derived-only",
        None,
        &MemoryWrite {
            project: "vapor".into(),
            scope: "cli".into(),
            operation_id: "op-1".into(),
            reference: "observation/firsthand-canary".into(),
            expected_revision: 0,
            reported_at: None,
            effective_at: Some(10),
            body: MemoryBody::Observation {
                text: "exclusive_field_observation_canary".into(),
                source: MemorySource::Firsthand,
            },
        },
        || 10,
        &|_| Ok(true),
    )
    .unwrap();
    db.write_field_memory(
        "derived-only",
        None,
        &MemoryWrite {
            project: "vapor".into(),
            scope: "cli".into(),
            operation_id: "op-2".into(),
            reference: "claim/firsthand-claim".into(),
            expected_revision: 0,
            reported_at: None,
            effective_at: Some(11),
            body: MemoryBody::Claim {
                proposition: "canary-prop".into(),
                statement: "exclusive_field_claim_canary".into(),
                evidence: vec![MemoryEdge {
                    observation: "observation/firsthand-canary#r1".into(),
                    relation: Relation::Supports,
                }],
            },
        },
        || 11,
        &|_| Ok(true),
    )
    .unwrap();

    let handle = SearchHandle::new(Some(search_db.clone()));
    handle
        .refresh(&db, Duration::from_secs(2), &|| false)
        .unwrap();
    assert_eq!(
        read_current(&handle, &db, |index| index.counts()),
        vec![("post".to_owned(), 1)]
    );
    for needle in [
        "exclusive_field_observation_canary",
        "exclusive_field_claim_canary",
    ] {
        let hits = read_current(&handle, &db, |index| {
            Ok(index
                .query(&SearchQuery::new(needle), None, 0, "derived-only")?
                .hits)
        });
        assert!(hits.is_empty(), "{needle}: {hits:?}");
        let legacy_hits = handle.forum_search(&db, None, needle, None, 10).unwrap();
        assert!(
            legacy_hits
                .iter()
                .all(|h| h.doc_id.starts_with("forum_post:") && !h.snippet.contains(needle)),
            "{needle}: {legacy_hits:?}"
        );
    }
    drop(handle);

    // Deleting and rebuilding search.db loses neither Forum posts nor Field memory.
    std::fs::remove_file(&search_db).unwrap();
    let rebuilt = SearchHandle::new(Some(search_db));
    assert_eq!(
        read_current(&rebuilt, &db, |index| Ok(ids(index, "Derived"))).len(),
        1
    );
}
