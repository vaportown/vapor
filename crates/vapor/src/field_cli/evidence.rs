// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::INVALID_REPLY;
use std::fmt::Write;
use vapor_proto::{
    field_evidence::{EvidenceOrder, EvidencePage, EvidenceSearch},
    field_memory::{MemoryBody, Relation},
};

pub(super) fn reply(
    query: &EvidenceSearch,
    bytes: &[u8],
    markdown: bool,
) -> Result<String, &'static str> {
    let page: EvidencePage = serde_json::from_slice(bytes).map_err(|_| INVALID_REPLY)?;
    if !query.accepts(&page) {
        return Err(INVALID_REPLY);
    }
    if !markdown {
        return serde_json::to_string(&page).map_err(|_| INVALID_REPLY);
    }
    let mut out = String::from("# Field evidence\n");
    if page.rows.is_empty() {
        out.push_str("\nNo matching evidence on this page.\n");
    }
    for row in page.rows {
        // Canonical references contain no Markdown delimiters for inline code.
        writeln!(out, "\n## `{}`\n", row.receipt.reference).unwrap();
        let body = match &row.body {
            MemoryBody::Observation { text, .. } => text,
            MemoryBody::Claim { statement, .. } => statement,
            MemoryBody::Withdraw { reason } => reason,
        };
        // Indent every line, so even markup, fences and links remain literal in Markdown readers.
        for label in [&row.actor, body] {
            if label
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
            {
                return Err(INVALID_REPLY);
            }
            for line in label.split('\n') {
                writeln!(out, "    {line}").unwrap();
            }
            out.push('\n');
        }
        if let MemoryBody::Claim { evidence, .. } = row.body {
            for edge in evidence {
                if !vapor_proto::field_memory::exact_reference(&edge.observation)
                    .is_some_and(|(name, _)| name.starts_with("observation/"))
                {
                    return Err(INVALID_REPLY);
                }
                let relation = match edge.relation {
                    Relation::Supports => "Supports",
                    Relation::Challenges => "Challenges",
                };
                writeln!(out, "- {relation} `{}`", edge.observation).unwrap();
            }
        }
    }
    if let Some(offset) = page.next_offset {
        let position = match query.order {
            EvidenceOrder::Pins => "input offset",
            EvidenceOrder::Relevance => "ranked offset",
        };
        writeln!(out, "\nContinue at {position} {offset}.").unwrap();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn pages_are_bound_to_the_input_window_and_print_markup_as_literal_source() {
        let mut q:EvidenceSearch=serde_json::from_value(json!({"project":"book","pins":["observation/a#r1","observation/b#r1","observation/c#r1"],"text":"mArK","known_through":3})).unwrap();
        let mut row = json!({"project":"book","scope":"read","actor":"mission/check","receipt":{"reference":"observation/a#r1","sequence":3,"recorded_at":1},
            "body":{"kind":"observation","source":{"kind":"firsthand"},"text":"MARK\n</pre>\n```\n![fetch](https://example.invalid/picture)"},"witnesses":[]});
        let page = |r: Value| serde_json::to_vec(&json!({"rows":[r],"next_offset":2})).unwrap();
        let rendered = reply(&q, &page(row.clone()), true).unwrap();
        assert!(rendered.contains("\n    </pre>\n    ```\n    ![fetch]"));
        assert!(!rendered.contains("\n![fetch]"));
        let mut wrong = row.clone();
        wrong["receipt"]["reference"] = json!("observation/c#r1");
        assert_eq!(reply(&q, &page(wrong), false), Err(INVALID_REPLY));
        wrong = row.clone();
        wrong["project"] = json!("another");
        assert_eq!(reply(&q, &page(wrong), true), Err(INVALID_REPLY));
        wrong = row.clone();
        wrong["body"]["text"] = json!("no match");
        assert_eq!(reply(&q, &page(wrong), false), Err(INVALID_REPLY));
        let duplicate =
            serde_json::to_vec(&json!({"rows":[row.clone(),row.clone()],"next_offset":2})).unwrap();
        assert_eq!(reply(&q, &duplicate, false), Err(INVALID_REPLY));
        q.offset = 2;
        assert_eq!(reply(&q, &page(row.clone()), true), Err(INVALID_REPLY));
        q.offset = 0;
        row["body"]["text"] = json!("mark\u{001b}clear");
        assert_eq!(reply(&q, &page(row), true), Err(INVALID_REPLY));
    }
    #[test]
    fn relevance_rejects_wrong_order_and_duplicate_pins_even_with_altered_text() {
        let query = json!({"project":"book","pins":["observation/a#r1","observation/b#r1","observation/c#r1"],"text":"Fern"});
        let default: EvidenceSearch = serde_json::from_value(query.clone()).unwrap();
        assert!(
            serde_json::to_value(default)
                .unwrap()
                .get("order")
                .is_none()
        );
        let mut ranked = query;
        ranked["order"] = json!("relevance");
        let mut ranked: EvidenceSearch = serde_json::from_value(ranked).unwrap();
        let row = |pin: &str, text: &str| {
            json!({
                "project":"book","scope":"read","actor":"person","receipt":{"reference":pin,"sequence":1,"recorded_at":1},
                "body":{"kind":"observation","source":{"kind":"firsthand"},"text":text},"witnesses":[]
            })
        };
        let whole = row("observation/c#r1", "fern");
        let partial = row("observation/a#r1", "A fern.");
        let page = |rows: Value, next: Option<usize>| {
            serde_json::to_vec(&json!({"rows":rows,"next_offset":next})).unwrap()
        };
        let good = page(json!([whole, partial]), Some(2));
        assert!(
            reply(&ranked, &good, true)
                .unwrap()
                .contains("Continue at ranked offset 2.")
        );
        for bad in [
            json!([partial, whole]),
            json!([whole, row("observation/c#r1", "A fern.")]),
            json!([whole, row("observation/outside#r1", "A fern.")]),
        ] {
            assert_eq!(
                reply(&ranked, &page(bad, Some(2)), false),
                Err(INVALID_REPLY)
            );
        }
        ranked.offset = 2;
        assert_eq!(
            reply(&ranked, &page(json!([whole, partial]), None), false),
            Err(INVALID_REPLY)
        );
        ranked.text = None;
        assert!(!ranked.valid());
    }
}
