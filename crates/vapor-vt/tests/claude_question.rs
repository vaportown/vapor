// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude Code's own question, drawn as 2.1.358 draws it. The client changes the case of its
//! hints from one version to the next, and its key row gets shorter in a narrow terminal.

use proptest::prelude::*;
use std::collections::HashSet;
use vapor_vt::question::{Control, Kind, Question, Submit, read_live_question, read_question};
use vapor_vt::{ClientDialog, ProviderKind, VtScreen, client_dialog_lines, client_rows};

const WIDE: &str = "↑/↓ to navigate · enter to select · esc to cancel";
const NARROW: &str = "enter to select · esc to cancel";
const TABS: &str = "  Ask  Format   Target   Submit";
const BOXES: &str = "\
────────────────────────────────────────────────────────────
  Ask · Format

  Which format?
  ❯ 1. [✔] PNG
           Use PNG
    2. [ ] JPEG
           Use JPEG
    3. [ ] Type something else
       Submit

  ↑/↓ to navigate · space to toggle · esc to cancel";
const QUESTION: &str = "\
────────────────────────────────────────────────────────────
  Ask · Parser

  Which parser should stay?
  ❯ 1. Old
       Use the old one
    2. New
       Use the new one
    3. Type something else

  ↑/↓ to navigate · enter to select · esc to cancel";

fn rows(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

fn read(text: &str) -> Option<Question> {
    read_question(ProviderKind::ClaudeCode, &rows(text))
}

/// The question as a terminal with this many columns shows it.
fn live(text: &str, columns: usize) -> Option<Question> {
    let mut screen = VtScreen::new(60, columns, 0);
    screen.feed(text.replace('\n', "\r\n").as_bytes());
    let rows = client_rows(ProviderKind::ClaudeCode, &screen);
    read_live_question(ProviderKind::ClaudeCode, &screen, &rows)
}

fn choices(question: &Question) -> (Vec<&str>, usize) {
    match &question.control {
        Control::Choices { labels, selected } => {
            (labels.iter().map(String::as_str).collect(), *selected)
        }
        _ => panic!("no choices"),
    }
}

// [queue.first] [queue.unsure] If the hook isn't running, the question
// can outlast the client's report of its words.
#[test]
fn tabs_and_boxes_show_the_current_prompt_without_offering_keys() {
    let tabs = QUESTION.replace("  Ask · Parser", TABS);
    let both = BOXES
        .replace("  Ask · Format", TABS)
        .replace("       Submit", "       Next");
    for (width, screen, ask) in [
        (
            40,
            tabs.replace(TABS, "  Ask  Image format   Target build\n   Submit")
                .replace(WIDE, NARROW),
            "Which parser should stay?",
        ),
        (
            40,
            tabs.replace(
                TABS,
                "  Ask  Image format   Target build\n   Display name   Output size\n   Submit",
            )
            .replace(WIDE, NARROW),
            "Which parser should stay?",
        ),
        (
            60,
            both.replace(
                TABS,
                "  Ask  Image format   Target build   Display name\n   Output size   Submit",
            )
            .replace("↑/↓ to navigate", "←/→ to switch"),
            "Which format?",
        ),
        (
            80,
            tabs.replace("navigate · ", "navigate · ←/→ to switch · "),
            "Which parser should stay?",
        ),
        (
            60,
            tabs.replace("↑/↓ to navigate", "←/→ to switch"),
            "Which parser should stay?",
        ),
        (40, tabs.replace(WIDE, NARROW), "Which parser should stay?"),
        (80, BOXES.to_owned(), "Which format?"),
        (40, BOXES.replace("↑/↓ to navigate · ", ""), "Which format?"),
        (
            80,
            both.replace("navigate · ", "navigate · ←/→ to switch · "),
            "Which format?",
        ),
    ] {
        let panel = live(&screen, width).unwrap_or_else(|| panic!("{screen}"));
        assert!(panel.control == Control::Preview);
        assert_eq!(panel.original, ask);
        assert_eq!(
            client_dialog_lines(ProviderKind::ClaudeCode, &rows(&screen)),
            Some(ClientDialog::Question)
        );
        assert!(live(&format!("{screen}\n❯ Private draft"), width).is_none());
        assert!(live(&screen.replace(ask, ""), width).is_none());
    }
    for heading in [
        "  Ask  Image format   Target build",
        "  Ask  Image format   Target build\n  Private   Submit",
        "  Ask  Image format\n   Submit",
        "  Ask  Image format   Target build\n\n   Submit",
    ] {
        assert!(read(&tabs.replace(TABS, heading).replace(WIDE, NARROW)).is_none());
    }
}

// [queue.unsure] The client's hints lost their capitals between 2.1.339 and 2.1.358.
#[test]
fn a_question_reads_whatever_the_case_and_the_length_of_its_key_row() {
    for keys in [
        WIDE,
        NARROW,
        "↑/↓ to navigate · Enter to select · Esc to cancel",
        "Enter to select · Esc to cancel",
    ] {
        let text = QUESTION.replace(WIDE, keys);
        let question = read(&text).unwrap_or_else(|| panic!("{keys}"));
        assert_eq!(
            question.original,
            "Which parser should stay?\n\nOld\nUse the old one\n\nNew\nUse the new one"
        );
        assert_eq!(choices(&question), (vec!["Old", "New"], 1));
        assert_eq!(question.kind, Kind::Claude);
        assert_eq!(question.submit, Submit::Enter);
        assert_eq!(
            client_dialog_lines(ProviderKind::ClaudeCode, &rows(&text)),
            Some(ClientDialog::Question),
            "{keys}"
        );
    }
}

// [queue.changed] An answer follows the pointer, so only the pointer may differ on its way.
#[test]
fn the_pointer_moves_without_changing_the_question() {
    let first = read(QUESTION).unwrap();
    let moved = QUESTION.replace("❯ 1.", "  1.").replace("    2.", "  ❯ 2.");
    let second = read(&moved).unwrap();
    assert_eq!(choices(&second), (vec!["Old", "New"], 2));
    assert!(first.body == second.body && first.original == second.original);
    for changed in [
        moved.replace("Which parser", "Which lexer"),
        moved.replace("Use the new one", "Use the newest one"),
        moved.replace("Ask · Parser", "Ask · Lexer"),
        moved.replace(WIDE, NARROW),
    ] {
        assert!(read(&changed).unwrap().body != first.body, "{changed}");
    }
}

// [queue.unsure] In plan mode the client names its plan between the rule and the question.
#[test]
fn a_question_in_plan_mode_leaves_out_the_plan() {
    let planned = QUESTION.replace(
        "  Ask · Parser",
        "  Planning: ~/plans/sort-the-parts-of-the-sample-folder-by-\n  size.md\n\n  Ask · Parser",
    );
    assert!(read(&planned).unwrap() == read(QUESTION).unwrap());
}

// [queue.unsure] A page in a write-in can differ from the page in the
// client's report. Read no part of the draft or the answers under review.
#[test]
fn editing_and_reviewing_show_only_the_public_prompt() {
    let writing = QUESTION
        .replace("  Ask · Parser", TABS)
        .replace("❯ 1.", "  1.")
        .replace("    3. Type something else", "  ❯ 3. Private draft")
        .replace("enter to select", "enter to submit · ctrl+g to edit in Vim");
    let narrow = writing
        .replace("↑/↓ to navigate · ", "")
        .replace("in Vim", "in\n  Vim");
    let boxes = BOXES
        .replace("  Ask · Format", TABS)
        .replace("❯ 1.", "  1.")
        .replace("    3. [ ] Type something else", "  ❯ 3. [✔] Private draft")
        .replace("       Submit", "       Next")
        .replace(
            "space to toggle",
            "enter to confirm · ctrl+g to edit in Vim",
        );
    let review = format!(
        "{TABS}\n\n  Format:  Private draft\n  Target:  Linux\n\n  ❯ 1. Submit answers\n    2. Cancel\n\n  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel"
    );
    for (text, width, expected) in [
        (&writing, 80, "Which parser should stay?"),
        (&narrow, 40, "Which parser should stay?"),
        (&boxes, 80, "Which format?"),
        (&review, 80, "Submit answers"),
    ] {
        let panel = live(text, width).unwrap_or_else(|| panic!("{text}"));
        assert!(panel.control == Control::Preview);
        assert_eq!(panel.original, expected);
        assert!(!panel.body.contains("Private"));
    }
    for text in [
        writing.replace("❯ 3.", "  3."),
        writing.replace("ctrl+g", "missing"),
        boxes.replace("Next", "Unknown"),
        review.replace("Cancel", "New action"),
    ] {
        assert!(read(&text).is_none());
    }
}

// [queue.unsure] [queue.person-answers]
#[test]
fn the_text_field_is_no_answer_and_keeps_its_draft_to_itself() {
    for typed in ["Type  something else", "type SOMETHING else"] {
        let near = read(&QUESTION.replace("Type something else", typed)).unwrap();
        assert!(near.control == Control::Preview);
        assert_eq!(near.original, "Which parser should stay?");
        assert!(!near.body.contains(typed));
    }
    // The client answers with the draft too, whichever choice the pointer is on.
    for draft in [
        "a private note",
        "4. Keep both",
        "a private note that goes on\n       in a second row",
        "Type something else\n       that is private",
    ] {
        assert!(
            read(&QUESTION.replace("Type something else", draft)).is_none(),
            "{draft}"
        );
    }
    let on_it = QUESTION.replace("❯ 1.", "  1.").replace("    3.", "  ❯ 3.");
    assert!(read(&on_it).is_none());
    assert!(read(&on_it.replace("enter to select", "enter to submit")).is_none());
    // A client without the field draws a dialog that nobody has seen yet.
    assert!(read(&QUESTION.replace("    3. Type something else\n", "")).is_none());
}

// [queue.unsure]
#[test]
fn a_list_in_the_question_or_a_description_is_no_choice() {
    let listed = "\
────────────
  Ask · Step

  │ Which step comes first?
  │
  │ 1. Read the samples
  │ 2. Sort the samples
    1. Read
       1. Read them all
  ❯ 2. Sort
       2. Sort them all
    3. Type something else

  ↑/↓ to navigate · enter to select · esc to cancel";
    let question = read(listed).unwrap();
    assert_eq!(choices(&question), (vec!["Read", "Sort"], 2));
    assert_eq!(
        question.original,
        "Which step comes first?\n\n1. Read the samples\n2. Sort the samples\n\nRead\n1. Read them all\n\nSort\n2. Sort them all"
    );
    let short = QUESTION.replace("Which parser should stay?", "1. Read the samples");
    assert_eq!(choices(&read(&short).unwrap()), (vec!["Old", "New"], 1));
    assert!(
        read(&short)
            .unwrap()
            .original
            .starts_with("1. Read the samples\n\nOld")
    );
}

// [queue.unsure]
#[test]
fn only_the_lowest_title_in_its_column_begins_the_question() {
    let quoted = format!("⏺ It looked like this:\n  Ask · Lexer\n\n{QUESTION}");
    assert!(read(&quoted).unwrap() == read(QUESTION).unwrap());
    let described = read(&QUESTION.replace("Use the old one", "Ask · Nobody else")).unwrap();
    assert!(described.original.contains("Old\nAsk · Nobody else"));
    // The client draws a question without a short name too.
    let nameless = read(&QUESTION.replace("Ask · Parser", "Ask")).unwrap();
    assert_eq!(nameless.original, read(QUESTION).unwrap().original);
}

// [queue.unsure] A form that takes more than one key can't be answered by moving to a choice.
#[test]
fn other_forms_of_the_question_offer_nothing() {
    let several = QUESTION.replace("  Ask · Parser", "  Ask  Parser   Inputs   Submit");
    assert!(read(&several.replace(WIDE, NARROW)).unwrap().control == Control::Preview);
    for (form, text) in [
        ("tabs without the switch key on a wide screen", several),
        (
            "several with their own keys",
            QUESTION.replace(
                WIDE,
                "↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel",
            ),
        ),
        (
            "checkboxes without the submit row",
            QUESTION
                .replace(". Old", ". [ ] Old")
                .replace(". New", ". [✔] New")
                .replace("Type", "[ ] Type")
                .replace("enter to select", "space to toggle"),
        ),
        ("a cut key row", QUESTION.replace(WIDE, "esc to cancel")),
        (
            "rows above the screen",
            QUESTION.replace("  Ask · Parser\n", ""),
        ),
        (
            "rows between the choices and the keys",
            QUESTION.replace("  ↑/↓", "  ↑ 12 more lines\n  ↑/↓"),
        ),
        ("two pointers", QUESTION.replace("    2.", "  ❯ 2.")),
        ("no pointer", QUESTION.replace("❯", " ")),
        (
            "a missing choice",
            QUESTION.replace("    2. New\n", "    4. New\n"),
        ),
        (
            "a choice without a label",
            QUESTION.replace("1. Old", "1. "),
        ),
        (
            "a row that is no part of a choice",
            QUESTION.replace("    2. New\n", "  More parsers\n    2. New\n"),
        ),
        (
            "no question",
            QUESTION.replace("  Which parser should stay?\n", ""),
        ),
        (
            "more text than Home can show",
            QUESTION.replace("Which", &"Which ".repeat(3_000)),
        ),
        (
            "a hidden order of letters",
            QUESTION.replace("New", "N\u{202e}ew"),
        ),
        (
            "an editor under it",
            format!("{QUESTION}\n────────────\n❯ \n────────────"),
        ),
        (
            "a reply that quotes it",
            format!("{QUESTION}\n\n  That was the dialog."),
        ),
    ] {
        assert!(read(&text).is_none(), "{form}");
    }
}

// [queue.unsure] Rows keep no color, so nothing tells the end of a long label.
#[test]
fn a_label_that_can_go_on_shows_its_first_row() {
    let wrapped = "\
────────────────────────────────────
  Ask · Parser

  │ Which of the two parsers
  │ should stay in the sample
  │ folder?
  ❯ 1. Keep the old parser for
       every sample
       Use the old one because the
       samples need it
    2. New
       Use the new one
    3. Type something else

  enter to select · esc to cancel";
    let question = live(wrapped, 36).unwrap();
    assert_eq!(choices(&question).0, ["Keep the old parser for…", "New"]);
    assert_eq!(
        question.original,
        "Which of the two parsers should stay in the sample folder?\n\nKeep the old parser for\nevery sample\nUse the old one because the samples need it\n\nNew\nUse the new one"
    );
}

// [queue.unsure] Nobody could tell which of two buttons with the same words is which.
#[test]
fn choices_that_look_alike_keep_the_prompt_without_buttons() {
    let alike = "\
────────────────────────────────────
  Ask · Parser

  Which parser should stay?
  ❯ 1. Keep the old parser for
       every sample
    2. Keep the old parser for
       none of them
    3. Type something else

  enter to select · esc to cancel";
    for form in [
        alike.to_owned(),
        alike.replace("2. Keep the", "2. Keep  the"),
    ] {
        let panel = live(&form, 36).unwrap();
        assert!(panel.control == Control::Preview);
        assert_eq!(panel.original, "Which parser should stay?");
    }
    let apart = alike.replace("2. Keep the old", "2. Keep the new");
    assert_eq!(
        choices(&live(&apart, 36).unwrap()).0,
        ["Keep the old parser for…", "Keep the new parser for…"]
    );
}

// [queue.unsure] The client breaks a word that is longer than a row, and text without spaces.
#[test]
fn a_long_word_stays_whole() {
    let broken = "\
────────────────────────────────────────
  Ask · Parser

  │ サンプルフォルダーに残すパーサーは
  │ どちらですか。
  ❯ 1. Keep crates/parser/src/readers/
       empty_lines.rs
    2. New
       See https://docs.example.com/sa
       mples/parsers#empty-lists first
    3. Type something else

  enter to select · esc to cancel";
    let question = live(broken, 40).unwrap();
    assert_eq!(
        choices(&question).0,
        ["Keep crates/parser/src/readers/…", "New"]
    );
    assert_eq!(
        question.original,
        "サンプルフォルダーに残すパーサーはどちらですか。\n\nKeep crates/parser/src/readers/\nempty_lines.rs\n\nNew\nSee https://docs.example.com/samples/parsers#empty-lists first"
    );
}

// [queue.unsure] A full row reads as if more followed, except before and after an empty one.
#[test]
fn an_empty_row_ends_a_paragraph() {
    let paragraphs = "\
────────────────────────────────────────
  Ask · Parser

  │ Both of the sample parsers do well
  │
  │ crates/parser/src/readers/lines.rs
  │
  │ Which one should stay?
  ❯ 1. Old
    2. New
    3. Type something else

  enter to select · esc to cancel";
    assert_eq!(
        live(paragraphs, 40).unwrap().original,
        "Both of the sample parsers do well\n\ncrates/parser/src/readers/lines.rs\n\nWhich one should stay?\n\nOld\n\nNew"
    );
}

// [queue.unsure] The client wraps a line where the next word has no room. The space after a full
// row takes the first column of the next one, where nobody sees it.
#[test]
fn a_line_break_stays_where_the_next_word_had_room() {
    let listed = "\
────────────────────────────────────────
  Ask · Parser

  │ Both parsers read the sample files
  │ in the order of their names, as
  │ we asked.
  │
  │ Which one should stay in the
  │ folder with all of the samples?
  │ 1. Old
  │ 2. New
  ❯ 1. Old
    2. New
    3. Type something else

  enter to select · esc to cancel";
    assert_eq!(
        live(listed, 40).unwrap().original,
        "Both parsers read the sample files in the order of their names, as we asked.\n\nWhich one should stay in the folder with all of the samples?\n1. Old\n2. New\n\nOld\n\nNew"
    );
}

// [queue.unsure]
#[test]
fn choices_need_no_descriptions() {
    let bare = QUESTION
        .replace("       Use the old one\n", "")
        .replace("       Use the new one\n", "");
    let question = read(&bare).unwrap();
    assert_eq!(question.original, "Which parser should stay?\n\nOld\n\nNew");
    assert_eq!(choices(&question), (vec!["Old", "New"], 1));
}

// [queue.unsure] The classic renderer leaves the top of its editor right under the dialog.
#[test]
fn the_top_of_an_editor_under_the_dialog_is_not_part_of_it() {
    let rule = QUESTION.lines().next().unwrap();
    let title = " Dinner plans ─";
    let titled = format!(
        "{}{title}",
        "─".repeat(rule.chars().count() - title.chars().count())
    );
    assert!(read(&format!("{QUESTION}\n{titled}")).unwrap() == read(QUESTION).unwrap());
}

/// Short words as the client puts them on rows. The space after a full row begins the next one,
/// where nobody sees it.
fn wrap(text: &str, room: usize) -> Vec<String> {
    let mut words = text.split(' ');
    let mut rows = vec![words.next().unwrap_or_default().to_owned()];
    for word in words {
        let row = rows.last_mut().unwrap();
        if row.len() == room {
            rows.push(format!(" {word}"));
        } else if row.len() + 1 + word.len() > room {
            rows.push(word.to_owned());
        } else {
            row.push(' ');
            row.push_str(word);
        }
    }
    rows.iter().map(|row| row.trim_start().to_owned()).collect()
}

fn draw(
    paragraphs: &[String],
    options: &[(String, String)],
    selected: usize,
    columns: usize,
) -> String {
    let mut out = "─".repeat(columns) + "\n  Ask · Sample\n\n";
    if matches!(paragraphs, [only] if only.len() <= columns - 4) {
        out += &format!("  {}\n", paragraphs[0]);
    } else {
        let rows: Vec<_> = paragraphs
            .iter()
            .map(|paragraph| {
                let rows = wrap(paragraph, columns - 6).into_iter();
                rows.map(|row| format!("  │ {row}\n")).collect::<String>()
            })
            .collect();
        out += &rows.join("  │\n");
    }
    for (i, (label, description)) in options.iter().enumerate() {
        let pointer = if i + 1 == selected { '❯' } else { ' ' };
        let mut label = wrap(label, columns - 9).into_iter();
        out += &format!("  {pointer} {}. {}\n", i + 1, label.next().unwrap());
        for row in label.chain(wrap(description, columns - 9)) {
            out += &format!("       {row}\n");
        }
    }
    out += &format!("    {}. Type something else\n\n", options.len() + 1);
    out + "  " + if columns > 52 { WIDE } else { NARROW }
}

fn words(most: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec("[a-z]{1,9}", 1..=most).prop_map(|words| words.join(" "))
}

proptest! {
    // [queue.unsure] The text is the same whatever the width of the terminal.
    #[test]
    fn a_question_reads_the_same_at_every_width(
        paragraphs in proptest::collection::vec(words(30), 1..=3),
        options in proptest::collection::vec((words(4), words(20)), 2..=4),
        columns in prop_oneof![36usize..=48, 36usize..=160],
        pick in 0usize..4,
    ) {
        let first = |(label, _): &(String, String)| wrap(label, columns - 9).swap_remove(0);
        let labels: HashSet<_> = options.iter().map(first).collect();
        prop_assume!(labels.len() == options.len());
        let selected = pick % options.len() + 1;
        let shown = live(&draw(&paragraphs, &options, selected, columns), columns).unwrap();
        let (labels, at) = choices(&shown);
        prop_assert_eq!(at, selected);
        prop_assert_eq!(labels.len(), options.len());
        for (label, (whole, _)) in labels.iter().zip(&options) {
            prop_assert!(whole.starts_with(label.trim_end_matches('…')));
        }
        let text = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let all: Vec<_> = options.iter().map(|(l, d)| format!("{l} {d}")).collect();
        prop_assert_eq!(
            text(&shown.original),
            format!("{} {}", paragraphs.join(" "), all.join(" "))
        );
        let prompt = paragraphs.join("\n\n");
        prop_assert_eq!(shown.choice_prompt(), Some(prompt.as_str()));
        let start = format!("{prompt}\n\n");
        prop_assert!(shown.original.starts_with(&start), "{}", shown.original);
    }

    // [queue.unsure] [queue.person-answers]
    #[test]
    fn a_draft_in_the_text_field_is_never_offered(draft in "[ -~]{1,80}") {
        prop_assume!(!draft.trim().is_empty() && !draft.trim().eq_ignore_ascii_case("Type something else"));
        prop_assert!(read(&QUESTION.replace("Type something else", &draft)).is_none());
    }
}
