// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A synthetic, model-free check of what the composer actually returns.
//! All documents and relevance judgments are authored here. No account is needed.

use std::collections::HashSet;
use vapor_search::SearchIndex;
use vapor_search::history::{Batch, Change, Kind, Query};

const HOST: &str = "fixture-host";

struct Document {
    project: &'static str,
    kind: Kind,
    text: &'static str,
}

fn session(i: usize) -> String {
    let provider = ["codex", "claude", "antigravity"][i % 3];
    format!("{provider}:{i:024x}")
}

fn corpus() -> SearchIndex {
    use Kind::{ChapterSummary, Prompt, TurnSummary};
    let docs = [
        Document {
            project: "orchard",
            kind: Prompt,
            text: "Inspect the amber pear bins after the frost alarm.",
        },
        Document {
            project: "studio",
            kind: Prompt,
            text: "Move the amber microphone stand before recording the brass section.",
        },
        Document {
            project: "studio",
            kind: TurnSummary,
            text: "Replaced the damaged ribbon capsule. The room microphone stayed in place.",
        },
        Document {
            project: "signalling",
            kind: Prompt,
            text: "Tag the relay controller with the identifier RQ_48_CAL.",
        },
        Document {
            project: "signalling",
            kind: ChapterSummary,
            text: "The winter run ended after the team calibrated the relay controller and verified its cutover delay.",
        },
        Document {
            project: "orchard",
            kind: ChapterSummary,
            text: "The winter run ended after checking the frost alarm. Move the pear bins into storage.",
        },
        Document {
            project: "mapping",
            kind: Prompt,
            text: "Find the café on the western escarpment in the field notes.",
        },
        Document {
            project: "studio",
            kind: Prompt,
            text: "Check the acoustic panels in the café and list the damaged ones.",
        },
        Document {
            project: "ceramics",
            kind: Prompt,
            text: "Record the kiln's cooldown after loading the saffron glaze.",
        },
        Document {
            project: "ceramics",
            kind: TurnSummary,
            text: "The log now records the cooldown curve for the cranberry glaze.",
        },
        Document {
            project: "printing",
            kind: Prompt,
            text: "Save the letterpress alignment measurements for the bronze plate.",
        },
        Document {
            project: "printing",
            kind: TurnSummary,
            text: "The bronze plate was replaced and its alignment measurements were repeated.",
        },
    ];
    let index = SearchIndex::open_in_memory().unwrap();
    for (i, doc) in docs.iter().enumerate() {
        let text = if i == 8 {
            // The identifying request occurs well past the first excerpt.
            "Check the trays, roller, and ventilation before opening the log. ".repeat(30)
                + doc.text
        } else {
            doc.text.into()
        };
        index
            .history_apply(
                HOST,
                Batch {
                    session_id: session(i),
                    project: Some(doc.project.into()),
                    changes: vec![Change::Upsert {
                        exchange_id: format!("e_{i:024x}"),
                        started_at_secs: 100 + i as u64,
                        kind: doc.kind,
                        text,
                    }],
                },
            )
            .unwrap();
    }
    index
}

#[test]
fn judged_lookups_reach_their_prompt_or_summary_and_show_the_match() {
    let index = corpus();
    // Multiple documents are legitimate answers to the final request.
    let cases: &[(&str, &[usize], Option<&str>)] = &[
        ("pear bins", &[0, 5], Some("orchard")),
        ("ribbon capsule", &[2], None),
        ("RQ_48_CAL", &[3], None),
        ("cutover delay", &[4], None),
        ("cafe escarpment", &[6], None),
        ("saffron", &[8], None),
        ("safron", &[8], None),
        ("safforn", &[8], None),
        ("cranberry", &[9], None),
        ("alignment measurements", &[10, 11], Some("printing")),
    ];
    for &(query, acceptable, project) in cases {
        let result = index
            .history_page(
                HOST,
                &Query {
                    q: query.into(),
                    project: project.map(str::to_owned),
                    limit: Some(5),
                    ..Query::default()
                },
            )
            .unwrap();
        let ids: HashSet<_> = result.items.iter().map(|row| &row.id).collect();
        assert_eq!(
            ids.len(),
            result.items.len(),
            "duplicate passage for {query:?}"
        );
        let hit = result
            .items
            .iter()
            .find(|row| acceptable.iter().any(|&i| row.session_id == session(i)));
        let hit =
            hit.unwrap_or_else(|| panic!("no relevant result in the first five for {query:?}"));
        if acceptable == [8] {
            assert!(
                hit.excerpt.contains("saffron"),
                "excerpt omitted the deep match for {query:?}"
            );
        }
    }
}

#[test]
fn excerpts_show_the_matching_accented_word_in_long_paths() {
    let index = SearchIndex::open_in_memory().unwrap();
    let text = format!("{}café/calibration", "répertoire/".repeat(38));
    index
        .history_apply(
            HOST,
            Batch {
                session_id: session(0),
                project: Some("mapping".into()),
                changes: vec![Change::Upsert {
                    exchange_id: "e_000000000000000000000000".into(),
                    started_at_secs: 100,
                    kind: Kind::Prompt,
                    text,
                }],
            },
        )
        .unwrap();
    let query = Query {
        q: "cafe".into(),
        hybrid: true,
        ..Query::default()
    };
    let assert_excerpt = |page: vapor_search::history::Page| {
        assert_eq!(page.items.len(), 1);
        let excerpt = &page.items[0].excerpt;
        assert!(
            excerpt.contains("café/calibration"),
            "Missing hit in {excerpt:?}"
        );
        assert!(excerpt.starts_with('…'));
        assert!(excerpt.chars().count() <= 222);
    };
    assert_excerpt(index.history_page(HOST, &query).unwrap());

    let passages = index.pending_history_passages(HOST).unwrap();
    assert_eq!(passages.len(), 1);
    let int8 = [1; 256];
    let bits = [255; 32];
    index
        .write_history_vectors(HOST, &passages, &[(int8, bits)])
        .unwrap();
    let probe = vapor_search::QueryVector {
        model: vapor_search::history::vectors::GENERATION,
        int8: &int8,
        bits: &bits,
    };
    let page = index
        .history_page_with_vector(HOST, &query, Some(probe))
        .unwrap();
    assert!(page.used_vectors);
    assert_excerpt(page);
}
