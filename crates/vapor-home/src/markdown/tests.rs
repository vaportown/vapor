// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::grid::{Grid, Safe};
use crate::theme::{Colors, Depth, Rgb, Theme};
use proptest::prelude::*;

fn shown(rows: &[Line]) -> String {
    rows.iter().map(Line::text).collect::<Vec<_>>().join("\n")
}

fn pieces(rows: &[Line]) -> impl Iterator<Item = (&str, Inline, Option<WebLink>)> {
    rows.iter().flat_map(|row| &row.left).filter_map(|p| {
        let Piece::Text {
            text,
            tone: Tone::Markdown(mark),
            tap,
        } = p
        else {
            return None;
        };
        Some((
            text.as_str(),
            *mark,
            tap.as_ref().and_then(WebLink::from_tap),
        ))
    })
}

// [sessions.chapters]
#[test]
fn inline_marks_nest_and_code_stays_literal() {
    let rows = lines(
        "## Work\n\n**Keep *these* and `this`**. ~~Old~~ \\*word\\*.\n\n```md\n  **raw** [link](https://example.org)\n```",
        60,
    );
    assert_eq!(
        shown(&rows),
        "Work\n\nKeep these and this. Old *word*.\n\n  **raw** [link](https://example.org)"
    );
    assert!(pieces(&rows).any(|(s, m, _)| s == "these" && m.bold && m.italic));
    assert!(pieces(&rows).any(|(s, m, _)| s == "this" && m.bold && m.code));
    assert!(pieces(&rows).any(|(s, m, _)| s == "Old" && m.strike));
    assert!(pieces(&rows).any(|(s, m, _)| s.contains("**raw**") && m.code));
    assert!(pieces(&rows).all(|(_, _, web)| web.is_none()));
    assert_eq!(plain("This is **unfinished"), "This is **unfinished");
    assert_eq!(plain("```\n**unfinished"), "**unfinished");
}

#[test]
fn the_command_line_keeps_one_copyable_address_per_destination() {
    let pull = "https://github.com/demo/app/pull/42?tab=checks#logs";
    let text = format!("[**Tests**]({pull}) passed for [#42]({pull}).");
    assert_eq!(report(&text), format!("Tests #42 passed for #42.\n{pull}"));
    assert_eq!(report("Run `cargo test`."), "Run cargo test.");
}

// [missions.stop] [sessions.chapters] A local report has no browser action to reveal its path.
#[test]
fn named_local_reports_keep_a_copyable_path_without_a_web_action() {
    let path = "/work/reports/週次-check.md";
    let text = format!("Stopped. [**Report**](file://{path})");
    assert_eq!(report(&text), format!("Stopped. Report ({path})"));
    for width in [12, 40, 60, 80] {
        let rows = lines(&text, width);
        assert!(shown(&rows).replace('\n', "").contains(path), "{rows:?}");
        assert!(
            rows.iter()
                .flat_map(|row| &row.left)
                .all(|p| !matches!(p, Piece::Text { tap: Some(_), .. }))
        );
    }
    assert_eq!(plain(&format!("[{path}](file://{path})")), path);
    assert_eq!(
        plain(&format!("[file://{path}](file://{path})")),
        format!("file://{path}")
    );
    assert_eq!(
        plain("[Report](file:///work/a%20b.md)"),
        "Report (file:///work/a%20b.md)"
    );
    assert_eq!(plain("[Unsafe](file:///work/\u{202e}name)"), "Unsafe");
    assert_eq!(plain("[Other](file:////server/share/log)"), "Other");
    assert_eq!(plain("[Remote](file://server/share/log)"), "Remote");
    assert_eq!(plain("[Other](javascript:alert)"), "Other");
    assert_eq!(
        plain("[Notes](file:///work/a.md?view=full#L2)"),
        "Notes (/work/a.md)"
    );
}

#[test]
fn pr_numbers_labels_and_punctuation_survive_wrapping() {
    let pr = "https://github.com/demo/app/pull/42/files?diff=split#hunk";
    let url = "https://example.org/a_(b)";
    let text = format!(
        "[**Review** `main`]({pr}) and [#42]({pr}).\n{pr}\n({url}), <{url}>.\n\n[notes][n]\n\n[n]: {url}"
    );
    let rows = lines(&text, 60);
    assert_eq!(
        shown(&rows),
        "Review main #42 and #42.\ndemo/app#42\n(example.org/a_(b)), example.org/a_(b).\n\nnotes"
    );
    assert!(
        pieces(&rows).any(|(s, m, link)| s == "Review" && m.bold && link.unwrap().as_str() == pr)
    );
    assert!(pieces(&rows).any(|(s, m, _)| s == "main" && m.code && m.link));
    assert!(pieces(&rows).any(|(s, m, _)| s.contains("#42") && m.pull));
    for width in [12, 20, 40, 60, 80] {
        let lines = lines(&text, width);
        for (text, mark, web) in pieces(&lines) {
            assert_eq!(mark.link, web.is_some(), "{text}");
            if let Some(web) = web {
                assert!([pr, url].contains(&web.as_str()), "{web:?}");
            }
        }
        assert!(lines.iter().all(|l| l.text().width() <= width));
    }
}

#[test]
fn a_web_link_cannot_be_invented_from_code_an_image_or_an_unsafe_target() {
    for text in [
        "[click](javascript:alert(1))",
        "[file](file:///tmp/notes)",
        "[note](local.md)",
        "[old]([url])",
        "`https://example.org`",
        "![graph](https://example.org/graph.png)",
        "[click](https://example.org@elsewhere.invalid)",
        "<script>x()</script>",
    ] {
        let rows = lines(text, 40);
        assert!(pieces(&rows).all(|(_, _, link)| link.is_none()), "{rows:?}");
        assert!(!shown(&rows).is_empty(), "{text}");
    }
    let other = "https://example.org/demo/app/pull/42";
    assert_eq!(plain(other), "example.org/demo/app/pull/42");
    assert_eq!(
        plain("https://github.com.example.org/demo/app/pull/42"),
        "github.com.example.org/demo/app/pull/42"
    );
}

#[test]
fn a_bold_path_or_link_is_not_a_glob() {
    let rows = lines("See **/usr/local/bin** or **https://example.org/**.", 60);
    assert_eq!(shown(&rows), "See /usr/local/bin or example.org.");
    assert!(pieces(&rows).any(|(s, m, _)| s == "/usr/local/bin" && m.bold));
    assert!(pieces(&rows).any(|(s, m, web)| s == "example.org" && m.bold && web.is_some()));
    let globs = "src/**/test.rs and src/**/more.rs";
    assert_eq!(plain(globs), globs);
}

#[test]
fn a_summary_stops_at_a_word_boundary_even_with_only_one_row() {
    let rows = excerpt(
        "[**Notes**](https://example.org) for `release`",
        14,
        1,
        Tone::Dim,
    );
    assert_eq!(shown(&rows), "Notes for…");
    assert!(pieces(&rows).any(|(s, m, link)| s == "Notes" && m.bold && link.is_some()));
    assert!(matches!(
        rows[0].left.last(),
        Some(Piece::Text { tap: None, .. })
    ));
}

#[test]
fn a_single_row_joins_lines_and_keeps_the_ellipsis_out_of_the_link() {
    let link = "https://github.com/demo/app/pull/42";
    let text = format!("**Passed**\n[release checks](<{link}>)");
    let rows = preview(&text, 18, 1, Tone::Dim);
    assert_eq!(shown(&rows), "Passed release ch…");
    assert!(pieces(&rows).any(|(s, m, _)| s == "Passed" && m.bold));
    assert!(
        pieces(&rows).any(|(s, m, target)| {
            s == "release ch" && m.link && target.unwrap().as_str() == link
        })
    );
    assert!(
        matches!(rows[0].left.last(), Some(Piece::Text { text, tap: None, .. }) if text == "…")
    );
    let table = format!(
        "| Step | Result |\n|-|-|\n| {} | Pass |\n{}",
        "x".repeat(4096),
        "| y | z |\n".repeat(100)
    );
    let rows = preview(&table, 40, 1, Tone::Text);
    assert_eq!(rows.len(), 1);
    assert!(shown(&rows).contains("Result"));
}

#[test]
fn explicit_line_breaks_stay_in_the_same_quote_or_item() {
    let text = "> First\n> **Second**  \n> Third\n\n- One\n  Two\n  Three\n\nOutside";
    let rows = lines(text, 30);
    assert_eq!(
        shown(&rows),
        "│ First\n│ Second\n│ Third\n\n• One\n  Two\n  Three\n\nOutside"
    );
    assert!(pieces(&rows).any(|(s, m, _)| s == "Second" && m.bold));
}

#[test]
fn lists_hang_and_narrow_tables_keep_every_value() {
    let list = lines(
        "1. First **line** of work\n   - [x] Tested\n   - [ ] Ship\n2. Second\n\n> A quote",
        14,
    );
    let text = shown(&list);
    assert!(text.contains("1. First line\n   of work"), "{text}");
    for s in ["☑ Tested", "☐ Ship", "2. Second", "│ A quote"] {
        assert!(text.contains(s), "{s}: {text}");
    }
    let table = "| Item | Result | Runs |\n|:-----|:------:|-----:|\n| `api` | **Passed** | 12 |\n| UI | Failed | 4 |";
    for width in [9, 20, 40, 60, 80] {
        let rows = lines(table, width);
        let text = shown(&rows);
        assert!(
            rows.iter().all(|r| r.text().width() <= width),
            "{width}: {text}"
        );
        let tight = text.replace([' ', '\n', '│'], "");
        for s in [
            "Item", "Result", "Runs", "api", "Passed", "12", "UI", "Failed", "4",
        ] {
            assert!(tight.contains(s), "{width}: {s} in {text}");
        }
        assert!(
            pieces(&rows).any(|(s, m, _)| m.code && s.contains("api")),
            "{width}: {text}"
        );
    }
}

#[test]
fn marks_survive_color_changes_and_incremental_terminal_writes() {
    for (ink, paper) in [([235; 3], [10; 3]), ([10; 3], [249; 3])] {
        for depth in [Depth::None, Depth::Few, Depth::Full] {
            let theme = Theme {
                depth,
                colors: Some(Colors {
                    ink: Rgb(ink),
                    paper: Rgb(paper),
                }),
                ..Theme::default()
            };
            let mut old = Grid::new(10, 1);
            for mark in [
                Inline {
                    bold: true,
                    italic: true,
                    ..Inline::default()
                },
                Inline {
                    link: true,
                    pull: true,
                    ..Inline::default()
                },
                Inline {
                    code: true,
                    strike: true,
                    ..Inline::default()
                },
                Inline::default(),
            ] {
                let look = theme.look(Tone::Markdown(mark));
                assert_eq!(
                    (look.italic, look.underline, look.strike),
                    (mark.italic, mark.link, mark.strike)
                );
                if depth == Depth::None {
                    assert!(look.ink.is_none() && look.paper.is_none());
                }
                if let Some(crate::theme::Paint::Rgb(fg)) = look.ink {
                    let bg = match look.paper {
                        Some(crate::theme::Paint::Rgb(bg)) => bg,
                        _ => Rgb(paper),
                    };
                    assert!(fg.contrast(bg) >= 4.5);
                }
                let mut next = Grid::new(10, 1);
                next.put(0, 0, &Safe::new("mark"), look);
                let mut bytes = String::new();
                next.changes(&old, &mut bytes);
                crate::grid::tests::play(&mut old, &bytes);
                assert_eq!(old, next);
                bytes.clear();
                next.changes(&old, &mut bytes);
                assert!(bytes.is_empty());
            }
        }
    }
}

proptest! {
    // [sessions.chapters] Wrapping a local report never creates a web action.
    #[test]
    fn local_paths_stay_text(path in "[a-zA-Z0-9_é鍵%#./?\u{202e}-]{1,160}", width in 4usize..90) {
        let rows = lines(&format!("[Report](file:///{path})"), width);
        for row in rows {
            let text = row.text();
            prop_assert!(text.width() <= width);
            prop_assert_eq!(Safe::new(&text).as_str().to_owned(), text);
            prop_assert!(row.left.iter().all(|part| matches!(part, Piece::Text { tap: None, .. })), "{row:?}");
        }
    }

    #[test]
    fn partial_and_mixed_width_input_stays_inside_the_column(
        text in "[\\n\\r\\t **`_~\\\\|#><&/a-zA-Z0-9\\[\\]()é鍵👩‍🚀-]{0,180}",
        width in 4usize..90,
    ) {
        for row in lines(&text, width) {
            prop_assert!(row.left.iter().map(Piece::width).sum::<usize>() <= width, "{:?}",row);
            for piece in row.left {
                if let Piece::Text {text, ..} = piece {
                    prop_assert_eq!(Safe::new(&text).as_str().to_string(), text);
                }
            }
        }
    }
}
