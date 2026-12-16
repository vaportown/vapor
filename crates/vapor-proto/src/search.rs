// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Search wire types: one query, one hit, and one page, shared by the CLI, named
//! queries, and the merge of result lists from several hosts.
//!
//! Every document id is host-qualified (`<reference>@<origin host>`), so the same
//! row has the same id on every device. A hit carries its rank in each retriever
//! and the embedding model it was scored with, because BM25 scores from two hosts
//! are not comparable and ranks are. A page says which data class it searched and
//! whether anything in scope was left unsearched.
//!
//! `SearchQuery` and `SearchFilters` reject unknown fields: a request a daemon
//! cannot read in full fails instead of being half-answered, and a client learns
//! what a daemon reads from its advertised features before sending new fields.
//! `SearchHit` and `SearchPage` accept unknown fields, so a newer daemon can add
//! one without breaking an older client, and an enum value they do not know reads as
//! `Unknown` rather than failing the page. A request's filter that names a kind this
//! version does not know is refused when the query runs.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The version of these types; `SearchQuery.v` carries it.
pub const SEARCH_WIRE_VERSION: u32 = 1;

/// The local host accepts an explicit hybrid query over its private prompt history.
pub const HISTORY_HYBRID_FEATURE: &str = "history-hybrid-v1";

/// Only addressable posts are returned by the conversation panel search.
/// Reopen using the thread and inclusive post cursor on this same host.
#[derive(Clone, Serialize, Deserialize)]
pub struct ForumMatches {
    pub host_id: String,
    pub project: String,
    pub mode: ForumMode,
    pub partial: bool,
    pub hits: Vec<ForumMatch>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ForumMatch {
    pub id: String,
    pub thread_id: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForumMode {
    Lexical,
    Semantic,
}

/// The class of the text a document holds or a query reaches, lowest first.
/// `Forum` is what people and agents post; it is searched at every class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    /// Ids, paths, forge references, models, hosts, times, and counts; never sentences.
    Facts,
    /// Titles, summaries, needs-you asks, and error signatures written from a session.
    Derived,
    /// A session's own words: prompts and answers, kept only at a content level that keeps them.
    Content,
    /// Forum posts.
    Forum,
    /// A class a newer daemon named.
    #[serde(other)]
    Unknown,
}

impl DataClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Facts => "facts",
            Self::Derived => "derived",
            Self::Content => "content",
            Self::Forum => "forum",
            Self::Unknown => "unknown",
        }
    }

    /// Whether a query limited to `searched` may read a document of this class.
    pub fn within(self, searched: QueryClass) -> bool {
        match self {
            Self::Forum => true,
            Self::Unknown => false,
            class => class <= DataClass::from(searched),
        }
    }
}

/// The highest class of text a query reaches. Forum posts are searched at each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryClass {
    Facts,
    Derived,
    Content,
}

impl From<QueryClass> for DataClass {
    fn from(class: QueryClass) -> Self {
        match class {
            QueryClass::Facts => Self::Facts,
            QueryClass::Derived => Self::Derived,
            QueryClass::Content => Self::Content,
        }
    }
}

/// What a search result names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Session,
    Turn,
    Post,
    /// A piece of kept content, only on the host that keeps it.
    Chunk,
    /// A kind a newer daemon named.
    #[serde(other)]
    Unknown,
}

impl DocKind {
    pub const ALL: [DocKind; 4] = [Self::Session, Self::Turn, Self::Post, Self::Chunk];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Turn => "turn",
            Self::Post => "post",
            Self::Chunk => "chunk",
            Self::Unknown => "unknown",
        }
    }
}

/// One of the ranked lists a query fuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retriever {
    Lexical,
    Facts,
    Vector,
}

fn default_retrievers() -> Vec<Retriever> {
    vec![Retriever::Lexical, Retriever::Facts, Retriever::Vector]
}

fn default_limit() -> u32 {
    8
}

fn default_true() -> bool {
    true
}

fn default_class() -> QueryClass {
    QueryClass::Derived
}

/// Filters a view passes directly. Each list is a union; filters combine as an
/// intersection. Empty means no filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchFilters {
    #[serde(default)]
    pub project: Vec<String>,
    /// Project-relative path prefixes.
    #[serde(default)]
    pub path: Vec<String>,
    #[serde(default)]
    pub forge: Vec<String>,
    #[serde(default)]
    pub model: Vec<String>,
    #[serde(default)]
    pub host: Vec<String>,
    #[serde(default)]
    pub kind: Vec<DocKind>,
    #[serde(default)]
    pub since_ms: Option<u64>,
    #[serde(default)]
    pub until_ms: Option<u64>,
    #[serde(default)]
    pub author: Vec<String>,
    #[serde(default)]
    pub state: Vec<String>,
    #[serde(default)]
    pub error: Vec<String>,
}

/// A search request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    pub v: u32,
    /// Free text.
    pub text: String,
    #[serde(default)]
    pub filters: SearchFilters,
    /// A reference whose project gets the own-project prior, without filtering.
    #[serde(default)]
    pub near: Option<String>,
    /// The highest class of text searched.
    #[serde(default = "default_class")]
    pub class: QueryClass,
    #[serde(default = "default_limit")]
    pub limit: u32,
    /// Group the turns of one session.
    #[serde(default = "default_true")]
    pub group: bool,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_retrievers")]
    pub retrievers: Vec<Retriever>,
    #[serde(default)]
    pub explain: bool,
}

impl SearchQuery {
    /// A query for `text` with every default.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            v: SEARCH_WIRE_VERSION,
            text: text.into(),
            filters: SearchFilters::default(),
            near: None,
            class: default_class(),
            limit: default_limit(),
            group: true,
            cursor: None,
            retrievers: default_retrievers(),
            explain: false,
        }
    }
}

/// A hit's rank in each list, from 1; `None` when that list did not return it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrieverRanks {
    #[serde(default)]
    pub lexical: Option<u32>,
    #[serde(default)]
    pub facts: Option<u32>,
    #[serde(default)]
    pub vector: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// spec[impl search.query.mergeable]
pub struct HitScore {
    /// The fused score after priors, comparable only within one page.
    pub fused: f64,
    pub ranks: RetrieverRanks,
    /// SQLite's BM25 for the lexical match (lower is better), local to the host's corpus.
    #[serde(default)]
    pub bm25: Option<f64>,
    #[serde(default)]
    pub cosine: Option<f64>,
    /// The embedding model the cosine came from; lists merge by cosine only when it matches.
    #[serde(default)]
    pub embed_model: Option<String>,
    /// The ranking table that produced `fused`.
    pub ranking: String,
}

/// One result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    /// `<reference>@<origin host>`, the same on every device for the same row.
    pub doc: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub kind: DocKind,
    #[serde(default)]
    pub trail: Option<String>,
    #[serde(default)]
    pub turn: Option<u32>,
    #[serde(default)]
    pub post: Option<String>,
    pub host: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    pub at_ms: u64,
    pub title: String,
    /// At most 200 bytes: a turn's summary, a post's first sentence, or a chunk's best sentence.
    pub line: String,
    #[serde(default)]
    pub facts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub more_in_session: u32,
    pub score: HitScore,
    #[serde(default)]
    pub why: Vec<String>,
    /// The data class of the text that matched.
    pub class: DataClass,
    /// The command that returns the full document; empty when no command does.
    #[serde(default)]
    pub fetch: String,
}

/// Whether the vector list took part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorCoverage {
    Used,
    /// The embedding process did not answer in time; lexical and facts answered.
    Warming,
    /// No embedding process on this host, or vectors are off.
    None,
    /// A value a newer daemon named.
    #[serde(other)]
    Unknown,
}

/// Where content was searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentCoverage {
    None,
    Local,
    Remote,
    /// A value a newer daemon named.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCoverage {
    pub vector: VectorCoverage,
    pub content: ContentCoverage,
    #[serde(default)]
    pub missing_hosts: Vec<String>,
    #[serde(default)]
    pub scanned_bytes: u64,
}

/// What a query returns, locally or from a remote host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// spec[impl search.query.class-and-partial]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    #[serde(default)]
    pub next: Option<String>,
    pub answered_by: String,
    /// The data class this list searched.
    pub class: DataClass,
    /// True when a bound, a window, a missing embedding process, or an unreachable
    /// host left something in scope unsearched.
    pub partial: bool,
    pub coverage: SearchCoverage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn golden() -> serde_json::Value {
        let mut query = SearchQuery::new("relay strips source_path");
        query.filters = SearchFilters {
            project: vec!["project/p_01".into()],
            path: vec!["crates/vapord/".into()],
            kind: vec![DocKind::Turn, DocKind::Post],
            since_ms: Some(1_765_000_000_000),
            ..SearchFilters::default()
        };
        query.near = Some("trail/tr_01j9#ev_7a".into());
        let hit = SearchHit {
            doc: "trail/tr_01j9#ev_7a@h_3c".into(),
            reference: "trail/tr_01j9#ev_7a".into(),
            kind: DocKind::Turn,
            trail: Some("tr_01j9".into()),
            turn: Some(17),
            post: None,
            host: "h_3c".into(),
            project: Some("project/p_01".into()),
            project_name: Some("vapor".into()),
            at_ms: 1_765_229_400_000,
            title: "Relay redaction for trail routes".into(),
            line: "Fixed the relay scrub so source_path is removed at any depth.".into(),
            facts: BTreeMap::from([
                (
                    "forge".into(),
                    vec!["github.com/vaportown/vapor/pull/108".into()],
                ),
                ("model".into(), vec!["opus".into()]),
            ]),
            more_in_session: 3,
            score: HitScore {
                fused: 0.0325,
                ranks: RetrieverRanks {
                    lexical: Some(1),
                    facts: None,
                    vector: Some(4),
                },
                bm25: Some(-7.1),
                cosine: Some(0.62),
                embed_model: Some("embeddinggemma-2-text/256".into()),
                ranking: "ranking.v1".into(),
            },
            why: vec!["text".into(), "ident:source_path".into()],
            class: DataClass::Derived,
            fetch: "vapor trail read tr_01j9 --turn 17".into(),
        };
        let page = SearchPage {
            hits: vec![hit],
            next: None,
            answered_by: "h_3c".into(),
            class: DataClass::Derived,
            partial: true,
            coverage: SearchCoverage {
                vector: VectorCoverage::Warming,
                content: ContentCoverage::None,
                missing_hosts: vec!["h_9a".into()],
                scanned_bytes: 0,
            },
        };
        serde_json::json!({
            "query": query,
            "query_minimal": serde_json::from_str::<SearchQuery>(r#"{"v":1,"text":"envelope"}"#).unwrap(),
            "page": page,
        })
    }

    #[test]
    fn search_wire_types_match_their_fixture_byte_for_byte() {
        let mut rendered = serde_json::to_string_pretty(&golden()).unwrap();
        rendered.push('\n');
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/search-v1.json");
        if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
            std::fs::write(&path, &rendered).unwrap();
            return;
        }
        let expected = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            rendered, expected,
            "search wire drift; run `UPDATE_FIXTURES=1 cargo test -p vapor-proto` if intended"
        );
        let fixture: serde_json::Value = serde_json::from_str(&expected).unwrap();
        let query: SearchQuery = serde_json::from_value(fixture["query"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&query).unwrap(), fixture["query"]);
        let page: SearchPage = serde_json::from_value(fixture["page"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&page).unwrap(), fixture["page"]);
    }

    #[test]
    fn requests_reject_unknown_fields_and_responses_accept_them() {
        assert!(serde_json::from_str::<SearchQuery>(r#"{"v":1,"text":"x","later":1}"#).is_err());
        assert!(
            serde_json::from_str::<SearchQuery>(r#"{"v":1,"text":"x","filters":{"later":[]}}"#)
                .is_err()
        );
        let mut page = golden()["page"].clone();
        page["later"] = serde_json::json!(1);
        page["hits"][0]["later"] = serde_json::json!(1);
        page["coverage"]["later"] = serde_json::json!(1);
        assert!(serde_json::from_value::<SearchPage>(page.clone()).is_ok());
        // Values a newer daemon adds read as `Unknown`.
        page["class"] = serde_json::json!("later");
        page["hits"][0]["kind"] = serde_json::json!("later");
        page["hits"][0]["class"] = serde_json::json!("later");
        page["coverage"]["vector"] = serde_json::json!("later");
        page["coverage"]["content"] = serde_json::json!("later");
        let page: SearchPage = serde_json::from_value(page).unwrap();
        assert_eq!(page.class, DataClass::Unknown);
        assert_eq!(page.hits[0].kind, DocKind::Unknown);
        assert_eq!(page.coverage.vector, VectorCoverage::Unknown);
        assert_eq!(page.coverage.content, ContentCoverage::Unknown);
        // A query reaches only the three classes the design names.
        for class in ["facts", "derived", "content"] {
            let q = format!(r#"{{"v":1,"text":"x","class":"{class}"}}"#);
            assert!(serde_json::from_str::<SearchQuery>(&q).is_ok());
        }
        for class in ["forum", "unknown", "later"] {
            let q = format!(r#"{{"v":1,"text":"x","class":"{class}"}}"#);
            assert!(serde_json::from_str::<SearchQuery>(&q).is_err(), "{class}");
        }
    }

    // spec[verify search.query.class-and-partial]
    #[test]
    fn forum_text_is_searched_at_every_class_and_trail_text_up_to_the_query_class() {
        use DataClass::*;
        for searched in [QueryClass::Facts, QueryClass::Derived, QueryClass::Content] {
            assert!(Forum.within(searched));
            assert!(Facts.within(searched));
            assert!(!Unknown.within(searched));
        }
        assert!(!Derived.within(QueryClass::Facts));
        assert!(Derived.within(QueryClass::Derived));
        assert!(!Content.within(QueryClass::Derived));
        assert!(Content.within(QueryClass::Content));
    }
}
