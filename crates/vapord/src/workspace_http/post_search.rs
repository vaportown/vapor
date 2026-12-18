// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A scoped Forum search for the panel. Keep the mixed legacy CLI route
//! separate so old hosts cannot ignore a request for text-only results.
use super::{DaemonState, Error, Json, Query, State, StatusCode};
use serde::Deserialize;
use std::time::Duration;
use vapor_proto::search::{
    DocKind, ForumMatch, ForumMatches, ForumMode, QueryClass, Retriever, SearchQuery,
};
use vapor_search::{QueryVector, SearchError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    host_id: String,
    project: String,
    q: String,
    semantic: bool,
    limit: Option<u32>,
}

pub(super) async fn search(
    State(state): State<DaemonState>,
    Query(filter): Query<Filter>,
) -> Result<Json<ForumMatches>, Error> {
    if filter.host_id != state.host_id().0 {
        return Err((StatusCode::NOT_FOUND, "Unknown host".into()));
    }
    let limit = filter.limit.unwrap_or(20);
    let text = filter.q.trim();
    if text.is_empty()
        || text.len() > 512
        || text.chars().any(char::is_control)
        || filter.project.len() > 256
        || filter.project.chars().any(char::is_control)
        || filter.project.trim().is_empty()
        || filter.project.trim() == "*"
        || !(1..=50).contains(&limit)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a project, a search phrase and a limit up to 50".into(),
        ));
    }
    let vector = if filter.semantic {
        let inputs = [text.to_owned()];
        tokio::time::timeout(
            Duration::from_secs(3),
            super::embed_texts(&state, &inputs, "query", false),
        )
        .await
        .ok()
        .flatten()
        .and_then(|mut result| result.pop())
    } else {
        None
    };
    let query = post_query(text, filter.project, limit);
    crate::blocking::run(move || ranked_posts(&state, query, vector))
        .await
        .ok()
        .and_then(Result::ok)
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Forum search unavailable".into(),
            )
        })
}

fn post_query(text: &str, project: String, limit: u32) -> SearchQuery {
    let mut query = SearchQuery::new(text);
    query.filters.kind = vec![DocKind::Post];
    query.filters.project = vec![project];
    query.class = QueryClass::Facts;
    query.retrievers = vec![Retriever::Lexical];
    query.limit = limit;
    query
}

fn ranked_posts(
    state: &DaemonState,
    mut query: SearchQuery,
    vector: Option<([i8; 256], [u8; 32])>,
) -> Result<ForumMatches, SearchError> {
    let db = state
        .vapor_store()
        .map_err(|e| SearchError::Store(e.to_string()))?;
    let host_id = state.host_id().0.clone();
    let embedding = vector.as_ref().map(|(int8, bits)| QueryVector {
        model: vapor_search::SERVICE_MODEL,
        int8,
        bits,
    });
    if embedding.is_some() {
        query.retrievers.push(Retriever::Vector);
    }
    let (page, current) = state
        .search()
        .read(&db, vapor_search::READ_BUDGET, |index| {
            index.forum_posts(
                &query,
                embedding,
                DaemonState::now_secs().saturating_mul(1000),
                &host_id,
            )
        })?;
    let project = query.filters.project[0].clone();
    let mut result = ForumMatches {
        host_id,
        project,
        mode: ForumMode::Lexical,
        partial: page.partial || !current || page.next.is_some(),
        hits: vec![],
    };
    let titles = db
        .forum_index(&result.project)
        .map_err(SearchError::Store)?
        .threads;
    let needle = query.text.to_lowercase();
    for hit in page.hits {
        let Some(id) = hit.post.filter(|id| vapor_proto::valid_forum_post_id(id)) else {
            continue;
        };
        // Resolve the current post, including the normal imported-text scrub,
        // rather than exposing the possibly stale copy in a derived index.
        let Some(post) = db
            .forum_post_by_id(&id)
            .map_err(SearchError::Store)?
            .filter(|p| p.project == result.project)
        else {
            result.partial = true;
            continue;
        };
        if hit.score.ranks.vector.is_some() {
            result.mode = ForumMode::Semantic;
        }
        // The current index page has at most 100 threads. A hit on an
        // older thread can still open, without showing a stale title.
        let title = titles
            .iter()
            .find(|t| t.project == result.project && t.id == post.thread_id)
            .map(|t| t.title.as_str())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or("Forum post");
        result.hits.push(ForumMatch {
            id,
            thread_id: post.thread_id,
            title: title.chars().take(128).collect(),
            snippet: excerpt(&post.body, &needle),
        });
    }
    Ok(result)
}

// The search index keeps original source. Project the current, scrubbed
// post before centering a match so clipping cannot expose half a media fence.
// These are labels only. Opening a result must still load the original post.
// spec[impl forum.page.search]
fn reading_text(source: &str) -> std::borrow::Cow<'_, str> {
    use vapor_app_core::markdown::{ForumImage, MarkdownKind, markdown_document};

    if !source.contains("```vapor-sketch") && !source.contains("```vapor-image") {
        return source.into();
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Caption {
        layout: String,
        aria_label: String,
    }
    let mut text = String::new();
    for block in markdown_document(source) {
        if !text.is_empty() {
            text.push(' ');
        }
        match (block.kind, block.info.as_str()) {
            (MarkdownKind::Code, "vapor-image") => {
                text.push_str("Image");
                if let Some(image) = ForumImage::from_block(source, &block) {
                    text.push_str(" · ");
                    text.push_str(&image.alt);
                }
            }
            (MarkdownKind::Code, "vapor-sketch") => {
                text.push_str("Drawing");
                if let Some(json) = source
                    .get(block.start as usize..block.end as usize)
                    .and_then(|raw| raw.trim_end().strip_prefix("```vapor-sketch\n"))
                    .and_then(|body| body.strip_suffix("\n```"))
                    && json.len() <= 32_768
                    && let Ok(caption) = serde_json::from_str::<Caption>(json)
                    && caption.layout == "sketch"
                    && vapor_proto::selection_effects::identity_text(&caption.aria_label, 1024)
                {
                    text.push_str(" · ");
                    text.push_str(&caption.aria_label);
                }
            }
            (MarkdownKind::Literal, _) => return "Open the post to read the source.".into(),
            _ => {
                for run in block.runs.iter().filter(|r| !r.destination) {
                    text.push_str(&run.text);
                }
                for cell in block.cells {
                    text.push(' ');
                    for run in cell.runs.iter().filter(|r| !r.destination) {
                        text.push_str(&run.text);
                    }
                }
            }
        }
    }
    text.into()
}

fn excerpt(body: &str, needle: &str) -> String {
    let reading = reading_text(body);
    let body = reading.as_ref();
    let lower = body.to_lowercase();
    let start = lower
        .find(needle)
        .or_else(|| needle.split_whitespace().find_map(|s| lower.find(s)));
    let mut from = 0;
    if let Some(at) = start {
        let mut folded = 0;
        for (i, c) in body.char_indices() {
            folded += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            if folded > at {
                from = body.ceil_char_boundary(i.saturating_sub(48));
                break;
            }
        }
    }
    let mut snippet = String::new();
    if from > 0 {
        snippet.push('…');
    }
    snippet.extend(body[from..].trim_start().chars().take(190));
    snippet.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forum_search_fixture::{model_vector, scenario};
    use vapor_core::RoutingPolicy;

    // spec[verify forum.page.search]
    #[test]
    fn compact_search_keeps_the_prose_and_descriptions_without_opening_media() {
        let post = r#"# Harbor walk

**Low tide** near the trail.

```vapor-sketch
{"layout":"sketch","id":"walk","width":128,"height":80,"ariaLabel":"Camp to Cove","items":[{"kind":"label","x":60,"y":40,"text":"Camp"}]}
```

```vapor-image
{"file":"f_g2qcmbzc248wrna0vt0x58xjnn","sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93","mime":"image/png","bytes":69,"alt":"Marker"}
```

[Guide](vapor://library/11111111111111111111111111111111)"#;
        let snippet = excerpt(post, "harbor");
        assert!(
            snippet.contains("Harbor walk Low tide near the trail."),
            "{snippet}"
        );
        assert!(
            snippet.contains("Drawing · Camp to Cove Image · Marker Guide"),
            "{snippet}"
        );
        for hidden in ["sha256", "f_g2qc", "ariaLabel", "vapor:", "vapor-"] {
            assert!(!snippet.contains(hidden), "{snippet}");
        }
        let bad = post
            .replace("Camp to Cove", r"Use\u202eSettings")
            .replace("image/png", "text/html");
        let blocked = excerpt(&bad, "harbor");
        assert!(blocked.contains("Drawing Image Guide"), "{blocked}");
        assert!(!blocked.contains("Settings") && !blocked.contains("Marker"));
        assert_eq!(
            excerpt("ordinary raw code: { x }", "raw"),
            "ordinary raw code: { x }"
        );
    }

    #[test]
    fn opt_in_vectors_find_the_post_and_an_unavailable_model_preserves_lexical_results() {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let db = state.vapor_store().unwrap();
        scenario(&db, &mut || {});
        state
            .search()
            .refresh(&db, Duration::from_secs(5), &|| false)
            .unwrap();
        let text = ranked_posts(&state, post_query("coast", "design".into(), 20), None).unwrap();
        assert_eq!(text.mode, ForumMode::Lexical);
        assert_eq!(text.hits.len(), 1);
        assert!(!text.partial);
        let semantic = ranked_posts(
            &state,
            post_query("seaside", "design".into(), 20),
            Some(model_vector()),
        )
        .unwrap();
        assert_eq!(semantic.mode, ForumMode::Semantic);
        assert_eq!(semantic.hits.len(), 1);
        assert_eq!(semantic.hits[0].id, text.hits[0].id);
        assert_eq!(semantic.hits[0].thread_id, text.hits[0].thread_id);
        assert!(semantic.hits[0].snippet.contains("coast"));
        let other =
            ranked_posts(&state, post_query("embeddings", "vapor".into(), 1), None).unwrap();
        assert!(
            other.hits.is_empty(),
            "A question or decision is not a thread post"
        );
        let long = format!("{} 絵と東京", "é".repeat(500));
        assert!(excerpt(&long, "東京").contains("東京"));
    }

    #[tokio::test]
    async fn a_specific_host_project_and_mode_are_required() {
        use super::super::tests::call;
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let db = state.vapor_store().unwrap();
        let (thread, post) = db
            .forum_post("demo", None, "Checklist", "Agent", "Read the map.", 123)
            .unwrap();
        db.forum_post("other", None, "Checklist", "Agent", "Read the map.", 123)
            .unwrap();
        state
            .search()
            .refresh(&db, Duration::from_secs(5), &|| false)
            .unwrap();
        let path = format!(
            "/v1/forum/search/posts?host_id={}&q=map&project=",
            state.host_id().0
        );
        let app = crate::http::router_with_auth(state, Some("local-test".into()));
        for invalid in [
            "demo",
            "*&semantic=false",
            "demo%0A&semantic=false",
            &format!("{}&semantic=false", "z".repeat(257)),
            "&semantic=false",
            "demo&semantic=false&limit=51",
        ] {
            let (code, _) = call(&app, &format!("{path}{invalid}"), None).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
        }
        let (code, _) = call(
            &app,
            "/v1/forum/search/posts?host_id=unknown-host&project=demo&q=map&semantic=false",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        let (code, bytes) = call(&app, &format!("{path}demo&semantic=false"), None).await;
        assert_eq!(code, StatusCode::OK);
        let result: ForumMatches = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].id, post.id);
        assert_eq!(result.hits[0].title, "Checklist");
        assert_eq!(result.hits[0].thread_id, thread.id);
    }
}
