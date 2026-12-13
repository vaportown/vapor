// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

fn words(runs: &[MarkdownRun]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

// spec[verify markdown.rich.shared]
// spec[verify markdown.source.utf8]
#[test]
fn a_brief_has_readable_steps_and_copyable_code() {
    let input = "## Café 🪶\n\nVerify **every** change.\n\n1. Run `cargo test`.\n2. Review *all* failures.\n   - [x] Capture ~one~ example.\n\n```sh\n  echo '**literal**'\n```\n";
    let doc = markdown_document(input);
    assert_eq!(doc.len(), 6);
    assert_eq!(doc[0].kind, MarkdownKind::Heading);
    assert_eq!(doc[0].level, 2);
    assert_eq!(words(&doc[0].runs), "Café 🪶");
    assert!(doc[1].runs.iter().any(|r| r.strong && r.text == "every"));
    assert_eq!(
        &input[doc[2].start as usize..doc[2].end as usize].trim(),
        &"1. Run `cargo test`."
    );
    assert_eq!(doc[2].marker, "1.");
    assert_eq!(words(&doc[2].runs), "Run cargo test.");
    assert!(doc[2].runs.iter().any(|r| r.code && r.text == "cargo test"));
    assert_eq!(doc[3].marker, "2.");
    assert!(doc[3].runs.iter().any(|r| r.emphasis && r.text == "all"));
    assert_eq!(doc[4].marker, "☑");
    assert_eq!(doc[4].indent, 1);
    assert!(doc[4].runs.iter().any(|r| r.strike && r.text == "one"));
    assert_eq!(doc[5].kind, MarkdownKind::Code);
    assert_eq!(doc[5].info, "sh");
    assert_eq!(words(&doc[5].runs), "  echo '**literal**'\n");
}

// spec[verify markdown.rich.shared]
#[test]
fn tight_and_loose_items_keep_their_parents_and_following_paragraphs() {
    let source = "> 3. *Start*\n>    1. Child\n> 4. Finish\n\n---\n\n- One\n\n  Recheck.\n\n- Two\n\nNotes\nwrap here.";
    let doc = markdown_document(source);
    let markers: Vec<_> = doc.iter().map(|b| b.marker.as_str()).collect();
    assert_eq!(markers, ["3.", "1.", "4.", "", "•", "", "•", ""]);
    assert_eq!(doc[0].quote_depth, 1);
    assert_eq!(doc[1].indent, 1);
    assert_eq!(doc[3].kind, MarkdownKind::Rule);
    assert_eq!(doc[5].indent, 1);
    assert_eq!(words(&doc.last().unwrap().runs), "Notes wrap here.");
}

// spec[verify markdown.table.narrow]
#[test]
fn tables_keep_each_cell_including_empty_cells_and_escaped_pipes() {
    let doc = markdown_document("| Tool | State |\n| --- | --- |\n| `x` | A\\|B |\n| | ok |\n");
    assert_eq!(doc.len(), 3);
    assert_eq!(doc[0].kind, MarkdownKind::TableHeader);
    assert_eq!(doc[1].kind, MarkdownKind::TableRow);
    assert!(doc[1].cells[0].runs[0].code);
    assert_eq!(words(&doc[1].cells[1].runs), "A|B");
    assert_eq!(words(&doc[2].cells[0].runs), "");
    assert_eq!(words(&doc[2].cells[1].runs), "ok");
}

// spec[verify markdown.text.control]
#[test]
fn every_link_and_image_is_inert_and_its_destination_is_visible() {
    let s = "[shown](javascript:run) ![alt](https://cdn.invalid/p) [**review**](https://exa\u{202e}mple.invalid) <https://safe.invalid>\n\n<img src='x'>\n\n`a\u{1b}b\u{200d}c`";
    let doc = markdown_document(s);
    let text = doc.iter().map(|b| words(&b.runs)).collect::<String>();
    assert!(text.contains("shown (javascript:run)"));
    assert!(text.contains("alt (https://cdn.invalid/p)"));
    assert!(text.contains("review (https://exa⟦U+202E⟧mple.invalid)"));
    assert_eq!(text.matches("https://safe.invalid").count(), 1);
    assert!(text.contains("<img src='x'>"));
    assert!(text.contains("a⟦U+001B⟧b⟦U+200D⟧c"));
    assert!(!text.contains(['\u{1b}', '\u{202e}']));
    assert!(
        doc[0]
            .runs
            .iter()
            .any(|r| r.destination && r.text.contains("javascript:run"))
    );
}

// spec[verify markdown.budget.degrade]
#[test]
fn budgets_preserve_the_whole_source_without_prefix_parsing() {
    for source in [
        "é".repeat(MAX_BYTES / 2 + 1),
        format!("{}tail", "> ".repeat(MAX_DEPTH + 1)),
        "x\n\n".repeat(MAX_BLOCKS + 1),
        format!(
            "[k]: https://example.org/{}\n\n{}",
            "x".repeat(4096),
            "[k] ".repeat(600)
        ),
    ] {
        let doc = markdown_document(&source);
        assert!(!doc.is_empty());
        assert!(doc.iter().all(|b| b.kind == MarkdownKind::Literal));
        assert_eq!(
            doc.iter().map(|b| words(&b.runs)).collect::<String>(),
            source
        );
    }
}

// spec[verify markdown.source.utf8]
#[test]
fn tight_items_include_closing_delimiters_but_exclude_nested_children() {
    let body = "- **Review**\n- *one*\n  - ~test~\n- **[two](dest)**";
    let nodes = markdown_document(body);
    assert_eq!(
        nodes
            .iter()
            .map(|b| &body[b.start as usize..b.end as usize])
            .collect::<Vec<_>>(),
        ["- **Review**", "- *one*", "- ~test~", "- **[two](dest)**"]
    );
}

// spec[verify markdown.table.narrow]
#[test]
fn ragged_tables_never_silently_lose_a_trailing_cell() {
    for source in [
        "| Step | State |\n|---|---|\n| 1 | ✓ | blocked |\n",
        "a|b\n---|---\nx|y|z",
        "a|b\n---|---\nx|y||",
    ] {
        let doc = markdown_document(source);
        assert_eq!(doc.len(), 1);
        assert_eq!(doc[0].kind, MarkdownKind::Literal);
        assert_eq!(words(&doc[0].runs), source);
    }
    let doc = markdown_document("A|B\r\n---|---\r\nshort\r\nzz|ok| \r\n");
    assert_eq!(doc[0].kind, MarkdownKind::TableHeader);
    assert_eq!(doc.len(), 3);
    assert_eq!(doc[1].cells.len(), 2);
    assert_eq!(words(&doc[2].cells[1].runs), "ok");
}

// spec[verify markdown.budget.degrade]
#[test]
fn expensive_single_leaves_are_readable_in_bounded_slices() {
    for body in [
        "\u{1b}".repeat(4096),
        format!("ab{}{}", "\u{200d}".repeat(256), "x".repeat(3200)),
        format!("ab{}{}", "\u{200d}".repeat(1000), "x".repeat(3200)),
        format!("```sh\n{}```\n", "x\n".repeat(5000)),
        "a**b** ".repeat(2000),
        format!("{}tail", "👩‍🚀".repeat(20000)),
        format!("| {} | b |\n| --- | --- |\n| 1 | 2 |\n", "hdr".repeat(500)),
    ] {
        let blocks = markdown_document(&body);
        let mut end = 0;
        for b in &blocks {
            assert_eq!(b.kind, MarkdownKind::Literal);
            assert_eq!(b.start, end);
            assert!(b.end > b.start);
            end = b.end;
            let text = words(&b.runs);
            assert!(
                text.len() <= 3072 && text.lines().count() <= 48,
                "{} bytes, {} lines",
                text.len(),
                text.lines().count()
            );
            assert!(!text.starts_with('🚀'));
        }
        assert_eq!(end, body.len() as u64);
        assert_eq!(
            blocks.iter().map(|b| words(&b.runs)).collect::<String>(),
            visible(&body, true)
        );
    }
}

// spec[verify markdown.rich.shared]
#[test]
fn definitions_that_look_like_work_notes_are_not_hidden() {
    for s in [
        "Before\n\n[Stage]: Quarantine\n\nAfter",
        "## Before\n\n[step]: next\n[step]: Quarantine\n\nAfter [step]",
    ] {
        let doc = markdown_document(s);
        let rendered = doc.iter().map(|b| words(&b.runs)).collect::<String>();
        assert!(rendered.contains("Quarantine"));
        assert!(rendered.contains("After"));
    }
}

// spec[verify markdown.text.invisible-shown]
#[test]
fn commands_show_invisible_unicode_and_prose_preserves_emoji() {
    let src = "👩‍🚀\n\n$ git ad\u{200d}d -A\n\n`x\u{034f}y\u{fe0f}\u{2028}\u{2029}`";
    let doc = markdown_document(src);
    assert_eq!(words(&doc[0].runs), "👩‍🚀");
    assert_eq!(words(&doc[1].runs), "$ git ad⟦U+200D⟧d -A");
    assert_eq!(words(&doc[2].runs), "x⟦U+034F⟧y⟦U+FE0F⟧⟦U+2028⟧⟦U+2029⟧");
}

// spec[verify markdown.source.utf8]
#[test]
fn tight_autolinks_keep_their_closing_angle_bracket() {
    for source in ["- <https://example.invalid>", "- <someone@example.invalid>"] {
        let doc = markdown_document(source);
        assert_eq!((doc[0].start, doc[0].end), (0, source.len() as u64));
    }
}

// spec[verify markdown.rich.shared]
#[test]
fn a_list_prefix_cannot_hide_a_status_or_duplicate_definition() {
    for source in [
        "- [Stage]: Open\n- End",
        "- [Stage]: Open\n\n  End",
        "1. [Stage]: Open\n   - End",
        "> - [Stage]: Open\n> - End",
        "- [Stage]: Closed\n  [Stage]: Open\n\n  End",
    ] {
        let doc = markdown_document(source);
        let text = doc.iter().map(|b| words(&b.runs)).collect::<String>();
        assert!(
            text.contains("[Stage]: Open") && text.contains("End"),
            "{text:?}"
        );
        assert_eq!(text.matches("Open").count(), 1);
        assert!(
            !doc.iter()
                .any(|b| !b.marker.is_empty() && b.runs.is_empty())
        );
    }
}

// spec[verify markdown.text.invisible-shown]
#[test]
fn consecutive_commands_and_output_stay_on_separate_lines() {
    for source in [
        "$ git status\n$ git diff\nReview the output.",
        "% git status\r\n% git diff\r\nReview the output.",
        "**$** git status\n&#36; git diff\nReview the output.",
    ] {
        let doc = markdown_document(source);
        let prompt = if source.starts_with('%') { '%' } else { '$' };
        assert_eq!(
            words(&doc[0].runs),
            format!("{prompt} git status\n{prompt} git diff\nReview the output.")
        );
    }
}

// spec[verify markdown.text.invisible-shown]
#[test]
fn commands_span_style_runs_and_entities_but_not_new_lines_or_cells() {
    for source in [
        "$ git **ad\u{200d}d** -A",
        "% git ad&#x200d;d -A",
        "&#36; git ad&#8205;d -A",
        "**$** git ad\u{200d}d -A",
    ] {
        for separator in ["\n", "  \n", "\n\n"] {
            let doc = markdown_document(&format!("{source}{separator}👩‍🚀"));
            let text = doc.iter().map(|b| words(&b.runs)).collect::<String>();
            assert!(
                text.contains("ad⟦U+200D⟧d") && text.contains("👩‍🚀"),
                "{text:?}"
            );
        }
    }
    let table = markdown_document("A|B\n---|---\n$ git ad&#x200d;d|👩‍🚀");
    assert_eq!(words(&table[1].cells[0].runs), "$ git ad⟦U+200D⟧d");
    assert_eq!(words(&table[1].cells[1].runs), "👩‍🚀");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    // spec[verify markdown.source.utf8]
    #[test]
    fn uncertain_text_has_ordered_utf8_ranges_and_bounded_output(
        source in prop::collection::vec(prop_oneof![
            Just("`"), Just("**"), Just("\n"), Just("1. "), Just("☕"), Just("\u{1b}"), Just(" > "), Just("![x](z)"), Just("|"),Just("- [x] "),Just("text")
        ],0..96)
    ) {
        let s = source.concat();
        let doc = markdown_document(&s);
        let mut last = None;
        for b in &doc {
            prop_assert!(s.get(b.start as usize..b.end as usize).is_some());
            prop_assert!(last.is_none_or(|prev| prev < b.start));
            last = Some(b.start);
            for run in b.runs.iter().chain(b.cells.iter().flat_map(|c| &c.runs)) {
                prop_assert!(!run.text.contains('\u{1b}'), "terminal control");
            }
        }
        prop_assert_eq!(doc, markdown_document(&s));
    }
}
