// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Present one authorized Field search page with a reviewed, data-only app.
use super::INVALID_REPLY;
use std::fmt::Write;
use vapor_proto::{
    field_evidence::{EvidenceOrder, EvidencePage, EvidenceSearch, MAX_PAGE_BYTES},
    field_memory::{MemoryBody, MemoryEntry},
    portable_app::{AppDefinition, AppField, AppLayout},
};
use vapor_store::portable_app::VerifiedApp;

// The app sees the exact revision, selected text, kind, actor, and reported date.
// Field supplies no URL. A withdrawal has no statement. Never substitute its reason,
// a source link, an evidence edge, or the host's recording time for missing values.
struct Item<'a> {
    title: &'a str,
    note: Option<&'a str>,
    tag: &'a str,
    author: &'a str,
    reported_at: Option<u64>,
}

impl<'a> From<&'a MemoryEntry> for Item<'a> {
    fn from(row: &'a MemoryEntry) -> Self {
        let (tag, note) = match &row.body {
            MemoryBody::Observation { text, .. } => ("observation", Some(text.as_str())),
            MemoryBody::Claim { statement, .. } => ("claim", Some(statement.as_str())),
            MemoryBody::Withdraw { .. } => ("withdraw", None),
        };
        Self {
            title: &row.receipt.reference,
            note,
            tag,
            author: &row.actor,
            reported_at: row.reported_at,
        }
    }
}

fn label(field: AppField) -> &'static str {
    match field {
        AppField::Note => "note",
        AppField::Url => "url",
        AppField::Date => "date",
        AppField::Tag => "tag",
        AppField::Author => "author",
    }
}

fn group(layout: AppLayout) -> Option<AppField> {
    match layout {
        AppLayout::Date => Some(AppField::Date),
        AppLayout::Tag => Some(AppField::Tag),
        AppLayout::Author => Some(AppField::Author),
        AppLayout::Cards | AppLayout::List => None,
    }
}

// Keep record text on one line even when it contains a tab, newline, or quote.
fn literal(value: &str) -> Result<String, &'static str> {
    if value.chars().any(|c| {
        c.is_control() && !matches!(c, '\t' | '\n')
            || matches!(
                c,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    }) {
        return Err(INVALID_REPLY);
    }
    Ok(format!("{value:?}"))
}

impl Item<'_> {
    fn value(&self, field: AppField) -> Result<Option<String>, &'static str> {
        Ok(match field {
            AppField::Note => self.note.map(literal).transpose()?,
            AppField::Url => None,
            AppField::Date => self
                .reported_at
                .map(|seconds| format!("{} UTC", vapor_telemetry::time::utc_day(seconds))),
            AppField::Tag => Some(self.tag.to_owned()),
            AppField::Author => Some(literal(self.author)?),
        })
    }
}

// A heading requests its value even if the rows omit that field. Preserve pin or
// relevance order within this page, and print a shared heading only once.
fn items(def: &AppDefinition, rows: &[Item<'_>]) -> Result<String, &'static str> {
    let mut out = String::new();
    let heading = group(def.layout);
    let mut prior = None;
    for row in rows {
        if let Some(key) = heading {
            let value = row.value(key)?.unwrap_or_else(|| "unknown".into());
            if prior.as_ref() != Some(&value) {
                writeln!(out, "\nGroup by {}  {value}", label(key)).unwrap();
                prior = Some(value);
            }
        }
        let cards = def.layout == AppLayout::Cards;
        if cards {
            out.push('\n');
        }
        write!(out, "{:?}  {}", def.item_label, row.title).unwrap();
        for &field in &def.fields {
            if Some(field) != heading
                && let Some(value) = row.value(field)?
            {
                let separator = if cards { "\n  " } else { "  " };
                write!(out, "{separator}{}  {value}", label(field)).unwrap();
            }
        }
        out.push('\n');
    }
    Ok(out)
}

// spec[impl app.share.definition]
pub(super) fn inspect(app: &VerifiedApp) -> String {
    let release = app.release();
    let def = &release.definition;
    let mut out = format!(
        "App        {:?}\nID         {}\nVersion    {}\nPublisher  {}\nSHA-256    {}\nReusable   {}\nQuery      {}\n",
        def.name,
        def.id,
        def.version,
        release.publisher,
        release.digest,
        release.reusable,
        def.query
    );
    match group(def.layout) {
        Some(field) => writeln!(out, "Group by   {}", label(field)).unwrap(),
        None if def.layout == AppLayout::Cards => out.push_str("Layout     cards\n"),
        None => out.push_str("Layout     list\n"),
    }
    out.push_str("Fields     title");
    for &field in &def.fields {
        write!(out, ", {}", label(field)).unwrap();
    }
    if def.fields.contains(&AppField::Url) {
        out.push_str("\nField supplies no URL.");
    }
    out.push_str("\n\nSample data\n");
    let sample = Item {
        title: "observation/example#r1",
        note: Some("The first command played the sample."),
        tag: "observation",
        author: "Sample editor",
        reported_at: Some(1_709_164_800),
    };
    out.push_str(&items(def, &[sample]).expect("static sample text"));
    out
}

// spec[impl app.install.binding]
pub(super) fn render(
    app: &VerifiedApp,
    query: &EvidenceSearch,
    bytes: &[u8],
) -> Result<String, &'static str> {
    let release = app.release();
    if !release.reusable {
        return Err("Choose a release that permits reuse with Field.");
    }
    if bytes.len() > MAX_PAGE_BYTES {
        return Err(INVALID_REPLY);
    }
    let page: EvidencePage = serde_json::from_slice(bytes).map_err(|_| INVALID_REPLY)?;
    if !query.accepts(&page) {
        return Err(INVALID_REPLY);
    }
    let def = &release.definition;
    let mut out = format!("{:?}  v{}\n", def.name, def.version);
    if page.rows.is_empty() {
        out.push_str("\nNo matching evidence on this page.\n");
    } else {
        let rows: Vec<_> = page.rows.iter().map(Item::from).collect();
        out.push_str(&items(def, &rows)?);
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
    use super::super::tests::sample_app as app;
    use super::*;
    use serde_json::{Value, json};
    use vapor_store::portable_app::verify_release;

    fn query() -> EvidenceSearch {
        serde_json::from_value(json!({
            "project":"example", "known_through":4,
            "pins":["observation/first#r1", "claim/review#r1", "observation/later#r2"]
        }))
        .unwrap()
    }

    // spec[verify app.install.binding]
    // Two people use the same reference and app. Each host decides what the person may see.
    #[test]
    fn two_stores_render_their_own_pins_and_recheck_access_after_an_update() {
        use vapor_proto::field_memory::{MemoryWrite, MemoryWriteResult};
        use vapor_store::VaporStore;

        for (host, own, other) in [
            ("north", "Harbor note", "Valley note"),
            ("south", "Valley note", "Harbor note"),
        ] {
            let db = VaporStore::open_in_memory(host).unwrap();
            let write: MemoryWrite = serde_json::from_value(json!({
                "project":"example", "scope":"reading", "operation_id":"record",
                "reference":"observation/first", "expected_revision":0,
                "body":{"kind":"observation","text":own,"source":{"kind":"firsthand"}}
            }))
            .unwrap();
            assert!(matches!(
                db.write_field_memory(host, None, &write, || 10, &|_| Ok(true)),
                Ok(MemoryWriteResult::Saved { .. })
            ));
            let request = query();
            let view = |version: &str, protected: bool| {
                let page = db
                    .search_field_memory(host, None, &request, || 11, &|s| {
                        Ok(!protected || !s.contains(own))
                    })
                    .unwrap()
                    .unwrap();
                render(&app(version), &request, &serde_json::to_vec(&page).unwrap()).unwrap()
            };
            for version in ["release", "update"] {
                let shown = view(version, false);
                assert!(shown.contains("observation/first#r1") && shown.contains(own));
                assert!(!shown.contains(other));
                let hidden = view(version, true);
                assert!(hidden.contains("No matching evidence") && !hidden.contains(own));
            }
        }
    }

    fn page() -> Value {
        json!({"next_offset":2, "rows":[
            {"project":"example","actor":"reader","scope":"hidden-scope","reported_at":951782400,
             "receipt":{"reference":"observation/first#r1","recorded_at":10,"sequence":1},
             "body":{"kind":"observation","text":"One\nline\t\"here\"","source":{"kind":"quote","request_id":"hidden-request"}},
             "witnesses":["hidden-witness"]},
            {"project":"example","actor":"reader","scope":"hidden-scope","effective_at":1,
             "receipt":{"reference":"claim/review#r1","recorded_at":20,"sequence":3},
             "body":{"kind":"claim","statement":"Two","proposition":"hidden-proposition",
                     "evidence":[{"observation":"observation/hidden#r1","relation":"supports"}]},
             "witnesses":[]}
        ]})
    }

    // spec[verify app.share.definition]
    #[test]
    fn inspect_uses_sample_rows_and_identifies_the_release_and_grouping() {
        let app = app("update");
        let preview = inspect(&app);
        for value in [
            app.release().publisher.as_str(),
            app.release().digest.as_str(),
            "listening-club",
            "Friday picks",
            "true",
            "items.list",
            "Group by   author",
            "title, note, date, author",
            "Sample editor",
            "observation/example#r1",
            "2024-02-29 UTC",
        ] {
            assert!(preview.contains(value), "missing {value}");
        }
        assert!(!preview.contains("observation/first#r1"));
    }

    // spec[verify app.install.binding]
    #[test]
    fn reuse_is_required_even_when_the_result_is_empty() {
        // A disposable signing key signed this non-reusable example.
        let signed = concat!(
            r#"{"format":"vapor-app-release-v1","publisher":"4a37a20b0b037bea6a441fbce01f6662da9cc377d836fb0e50fd98e9b11a9d1a","#,
            r#""definition":{"format":"vapor-app-v1","id":"sample","version":1,"name":"Example","itemLabel":"Pick","#,
            r#""query":"items.list","layout":"tag","fields":["url"]},"reusable":false,"#,
            r#""digest":"750055ad70749c10ee05f520455fff02b33c00adc13204e07c98265001c8ca44","#,
            r#""signature":"a2817e6baa2ca5cbb1ba0624a02d106d7aa034fac48487700717759b6a1f76a75fef9f3ebb861531b624949b4ef6007ba7694690a50c0b264de1543c41679c02"}"#,
        );
        let app = verify_release(signed.as_bytes()).unwrap();
        let preview = inspect(&app);
        assert!(preview.contains("false") && preview.contains("Group by   tag"));
        assert!(preview.contains("no URL"));
        assert!(render(&app, &query(), br#"{"rows":[],"next_offset":2}"#).is_err());
    }

    #[test]
    fn the_same_page_has_stable_titles_with_selected_values_and_no_witnesses_or_links() {
        let bytes = serde_json::to_vec(&page()).unwrap();
        let list = render(&app("release"), &query(), &bytes).unwrap();
        let grouped = render(&app("update"), &query(), &bytes).unwrap();
        for text in [&list, &grouped] {
            assert!(text.contains(r#""Song"  observation/first#r1"#));
            assert!(text.contains("claim/review#r1"));
            assert!(text.contains(r#""One\nline\t\"here\"""#));
            assert!(text.contains("2000-02-29 UTC"));
            assert!(text.contains("Two"));
            assert!(
                !text.contains("hidden") && !text.contains("1970") && !text.contains("supports")
            );
            assert!(text.contains("input offset 2"));
        }
        assert_eq!(list.matches("reader").count(), 2);
        assert_eq!(grouped.matches("reader").count(), 1);
        let mut ranked = query();
        ranked.order = EvidenceOrder::Relevance;
        ranked.text = Some("missing".into());
        let empty = render(&app("release"), &ranked, br#"{"rows":[],"next_offset":2}"#).unwrap();
        assert!(empty.contains("ranked offset 2"));
    }

    #[test]
    fn cards_and_implicit_groups_omit_unselected_values_and_withdrawal_reasons() {
        let mut def = app("release").release().definition.clone();
        let mut fixture = page();
        fixture["rows"][1]["body"] = json!({"kind":"withdraw","reason":"hidden reason"});
        let page: EvidencePage = serde_json::from_value(fixture).unwrap();
        let rows: Vec<_> = page.rows.iter().map(Item::from).collect();
        def.fields = vec![AppField::Url, AppField::Tag];
        def.layout = AppLayout::Cards;
        let cards = items(&def, &rows).unwrap();
        assert!(cards.contains("\n  tag  observation") && cards.contains("\n  tag  withdraw"));
        assert!(!cards.contains("url") && !cards.contains("reader") && !cards.contains("One"));
        def.fields.clear();
        def.layout = AppLayout::Date;
        let grouped = items(&def, &rows).unwrap();
        assert!(grouped.contains("2000-02-29") && grouped.contains("unknown"));
        assert!(!grouped.contains("reader") && !grouped.contains("One"));
        def.layout = AppLayout::Tag;
        def.fields = vec![AppField::Note];
        let tags = items(&def, &rows).unwrap();
        assert!(tags.contains("withdraw") && !tags.contains("hidden"));
    }

    #[test]
    fn malformed_oversized_and_unrequested_pages_fail_before_output() {
        let app = app("update");
        let query = query();
        for (path, value) in [
            ("/rows/0/project", json!("other")),
            ("/rows/0/receipt/reference", json!("observation/later#r2")),
            ("/rows/0/receipt/sequence", json!(5)),
            ("/next_offset", json!(4)),
            ("/rows/1", page()["rows"][0].clone()),
            (
                "/rows/0/body/text",
                json!("\u{001b}]8;;https://example.invalid\u{0007}"),
            ),
            ("/rows/0/body/text", json!("text\u{202e}")),
            ("/rows/1/actor", json!("person\u{2066}")),
        ] {
            let mut bad = page();
            *bad.pointer_mut(path).unwrap() = value;
            assert_eq!(
                render(&app, &query, &serde_json::to_vec(&bad).unwrap()),
                Err(INVALID_REPLY),
                "{path}"
            );
        }
        let mut bytes = serde_json::to_vec(&page()).unwrap();
        assert_eq!(
            render(&app, &query, &bytes[..bytes.len() - 1]),
            Err(INVALID_REPLY)
        );
        bytes.resize(MAX_PAGE_BYTES, b' ');
        assert!(render(&app, &query, &bytes).is_ok());
        bytes.push(b' ');
        assert_eq!(render(&app, &query, &bytes), Err(INVALID_REPLY));
    }
}
