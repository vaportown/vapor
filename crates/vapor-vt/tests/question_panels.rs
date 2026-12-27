// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_vt::{ClientDialog, ProviderKind, VtScreen, client_dialog_lines};

#[test]
fn multiple_and_async_questions_are_not_permissions() {
    for panel in [
        "Question 1/2 (2 unanswered)\nPick one.\n› 1. Desktop\n  2. Phone\ntab to add notes | enter to submit answer | ←/→ to navigate questions | esc to interrupt",
        "2 of 2\nSecond\n› 1. Other\n  2. Other (write an answer)\nenter submit   ⌃] skip   ⇧→ prev question",
        "Question 1/1 (1 unanswered)\nWhat name?\n› Type your answer (optional)\nenter to submit answer | esc to interrupt",
    ] {
        let mut screen = VtScreen::new(24, 120, 0);
        screen.feed(panel.replace('\n', "\r\n").as_bytes());
        assert_eq!(
            client_dialog_lines(ProviderKind::Codex, &screen.visible_lines()),
            Some(ClientDialog::Question),
            "{panel}"
        );
    }
}

use vapor_vt::question::{Control, Kind, Recovery, read_question};

fn read(panel: &str) -> Option<vapor_vt::question::Question> {
    read_question(
        ProviderKind::Codex,
        &panel.lines().map(String::from).collect::<Vec<_>>(),
    )
}
const TARGET: &str = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. Desktop\n  2. Phone\ntab to add notes | enter to submit answer | esc to interrupt";

#[test]
fn only_a_known_queue_length_can_confirm_an_answer() {
    let last = "What date?\n\nType your answer\n\nenter submit   ⌃] skip   ⇧→ main prompt";
    let clipped = format!("{last}   ⇧← next question");
    assert_eq!(read(last).unwrap().pending, Some(1));
    assert_eq!(read(&clipped).unwrap().pending, None);
    assert_eq!(
        read(&format!("1 of 3\n{clipped}")).unwrap().pending,
        Some(3)
    );
    assert_eq!(read(TARGET).unwrap().pending, None);
}

#[test]
fn original_is_scoped_and_bindings_are_separate() {
    let panel = read(&format!("private history\n\n{TARGET}")).unwrap();
    assert_eq!(panel.kind, Kind::Request);
    assert!(!panel.original.contains("history"));
    assert!(
        panel.control
            == Control::Choices {
                labels: vec!["Desktop".into(), "Phone".into()],
                selected: 1
            }
    );
    assert!(read(&TARGET.replace("enter to", "f9 to")).unwrap().control == Control::Preview);
    assert!(
        read(&TARGET.replace("2. Phone", "4. Phone"))
            .unwrap()
            .control
            == Control::Preview
    );
    assert!(read(&format!("{TARGET}\n› Continue")).is_none());
    assert!(read(&TARGET.replace("1/1", "0/1")).is_none());
    assert!(read(&TARGET.replace("Phone", "Ph\u{202e}one")).is_none());
}

#[test]
fn real_claude_ask_has_labels_and_descriptions_but_exit_plan_has_no_keys() {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(include_bytes!(
        "fixtures/claude-ask-user-question-120x40.raw"
    ));
    let p = read_question(
        ProviderKind::ClaudeCode,
        &vapor_vt::client_rows(ProviderKind::ClaudeCode, &screen),
    )
    .unwrap();
    assert!(p.original.contains("You prefer tea."));
    assert!(!p.original.contains("AskUserQuestion"));
    assert!(
        matches!(p.control,Control::Choices{labels,..} if labels.starts_with(&["Tea".into(),"Coffee".into()]))
    );
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(include_bytes!(
        "fixtures/claude-exit-plan-question-120x40.raw"
    ));
    assert!(read_question(ProviderKind::ClaudeCode, &screen.visible_lines()).is_none());
}

#[test]
fn collapsed_queue_preserves_count_but_has_no_answers() {
    let text = "• Working (4s · esc to interrupt)\n• Queued follow-up inputs\n  ? 12 questions\n    ⇧← to answer\n\n› Ask Codex to do anything\n\n  GPT-6.3-Astra persistent · ~";
    let panel = read(text).unwrap();
    assert!(panel.original.contains("12 questions"));
    assert!(panel.control == Control::Reveal);
    assert!(read(&text.replace("12 questions", "2 question")).is_none());
}

proptest::proptest! {
    #[test]
    fn a_free_text_draft_cannot_supply_choices(n in 1..=99u8, value in "[a-zA-Z 0-9]{1,80}") {
        let editor = format!("Question 1/1 (1 unanswered)\nWhich one?\n› {n}. {value}\nenter to submit answer | esc to interrupt");
        proptest::prop_assert!(read(&editor).is_none());
    }

    #[test]
    fn input_split_does_not_change_a_question(lead in proptest::collection::vec(proptest::prelude::any::<u8>(),0..200),chunk in 1usize..80){
        let mut bytes=lead;
        bytes.extend_from_slice(TARGET.replace('\n',"\r\n").as_bytes());
        let render=|size|{
            let mut screen=VtScreen::new(40,80,0);
            for piece in bytes.chunks(size){screen.feed(piece)}
            read_question(ProviderKind::Codex,&screen.visible_lines())
        };
        proptest::prop_assert!(render(chunk)==render(bytes.len()));
    }
}

#[test]
fn previews_do_not_join_a_draft_with_earlier_terminal_output() {
    let layout = "1. private history\n› ignored editor\n\nChoose a version.\n\n› 1. Alpha\n  2. Other\nenter submit  ⌃] skip  ⇧→ main prompt";
    let p = read(layout).unwrap();
    assert!(!p.original.contains("private history"));
    assert!(matches!(p.control, Control::Choices { .. }));
    let draft = read(
        &layout
            .replace("  2. Other", "› 2. personal answer")
            .replace("› 1.", "  1."),
    )
    .unwrap();
    assert!(draft.control == Control::Recover(Recovery::BackToChoices { target: 1 }));
    assert!(!draft.original.contains("personal answer"));
    let text=read("2 of 2\nChoose a version.\n› 1. Alpha\n  2. Other\nenter submit ⌃] skip option 1/4 ⇧→ main prompt").unwrap();
    assert!(text.control == Control::Preview);
}

#[test]
fn a_timer_tick_keeps_the_question_but_a_new_control_invalidates_it() {
    let text = TARGET.replace("(1 unanswered)", "(1 unanswered) · auto-resolves in 1m 20s");
    let first = read(&text).unwrap();
    assert!(read(&text.replace("20s", "19s")).unwrap() == first);
    assert!(read(&text.replace("20s", "19s allow")).is_none());
    assert!(read(&text.replace("enter to", "f9 to")).unwrap() != first);
    let wrapped = TARGET.replace("(1 unanswered)", "(1 unans\nwered)");
    assert!(read(&wrapped).is_some());
}

#[test]
fn only_the_visible_cursors_own_binding_can_be_offered() {
    let list = "Question 1/1 (1 unanswered)\nChoose a color.\n  2. Red\n› 3. Blue\noption 3/4 | tab to add notes | enter to submit answer | esc to interrupt";
    let async_list =
        "Second\n\n› 2. Blue\n     and green\nenter submit ⌃] skip\noption 2/3 ⇧→ main prompt";
    let notes = TARGET.replace(
        "tab to add notes | enter to submit answer | esc to interrupt",
        "› Add notes\ntab or esc to clear notes | enter to submit answer",
    );
    let mapped = "Question 1/1 (1 unanswered)\nWhich color?\n› Type your answer (optional)\n⌃j to submit answer | esc to interrupt";
    for panel in [list, async_list, &notes, mapped] {
        let q = read(panel).unwrap();
        assert!(q.control != Control::Preview, "{}", q.original);
    }
    assert!(read(async_list).unwrap().original.contains("Blue"));
    assert!(read(&list.replace("3/4", "1/4")).unwrap().control == Control::Preview);
    assert!(read(&list.replace("2. Red", "1. Red")).unwrap().control == Control::Preview);
    assert!(read(&mapped.replace("⌃j", "⌃c")).unwrap().control == Control::Preview);
    assert!(read(&notes.replace("Add notes", "private note")).is_none());
}

#[test]
fn numbered_drafts_are_never_options_or_part_of_the_preview() {
    let editor = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. private draft\nenter to submit answer | esc to interrupt";
    let notes = "Question 1/1 (1 unanswered)\nWhich target?\n  1. Desktop\n  2. Phone\n› 3. private draft\ntab or esc to clear notes | enter to submit answer";
    let inline = "Question 1/1 (1 unanswered)\nWhich target?\n› 1. Desktop\n  2. Phone\n  3. private draft\ntab or esc to clear notes | enter to submit answer";
    for example in [
        editor,
        notes,
        inline,
        &editor.replace(
            "1. private draft",
            "Type your answer (optional)\nprivate draft",
        ),
        &inline.replace("3. private draft", "› Add notes\nprivate draft"),
    ] {
        assert!(read(example).is_none(), "a draft became a question");
    }
}

#[test]
fn an_async_preview_keeps_history_and_numbered_continuations_private() {
    let panel=read("1 of 2\nprivate previous conversation\n\nSecond\n\n› 1. Yes\n  2. Other\nenter submit ⌃] skip ⇧→ main prompt").unwrap();
    assert!(!panel.original.contains("private"));
    assert!(panel.original.starts_with("Second"));
    for tail in [
        "    3. even more",
        "    3. Other",
        "    3. Other (write an answer)",
    ] {
        let panel=read(&format!("2 of 2\nSecond\n\n  1. Yes\n› 2. private draft\n{tail}\nenter submit ⌃] skip ⇧→ prev question")).unwrap();
        assert!(panel.control == Control::Preview);
        assert!(!panel.original.contains("private"));
        assert!(!panel.body.contains("private"));
        assert!(panel.original.contains("Second"));
    }
}

#[test]
fn narrow_hints_retain_their_choice_or_editor_context() {
    let options = TARGET.replace(" | ", "\n");
    assert!(matches!(
        read(&options).map(|q| q.control),
        Some(Control::Choices { .. })
    ));
    let notes = options.replace(
        "tab to add notes\nenter to submit answer\nesc to interrupt",
        "› Add notes\ntab or esc to clear notes\nenter to submit answer",
    );
    assert!(matches!(
        read(&notes).map(|q| q.control),
        Some(Control::Notes { .. })
    ));
    assert!(read(&notes.replace("› Add notes", "› 1. private draft")).is_none());
}

#[test]
fn an_async_placeholder_with_a_continuation_is_private() {
    for marker in [
        "  1. Yes\n› 2. Other",
        "  1. Yes\n› 2. Other (write an answer)",
        "Type your answer",
    ] {
        let text = format!(
            "2 of 2\nSecond\n\n{marker}\n     private continuation\nenter submit ⌃] skip ⇧→ prev question"
        );
        let Some(q) = read(&text) else { continue };
        assert!(!q.original.contains("private"));
        assert!(!q.body.contains("private"));
        assert!(q.control == Control::Preview);
    }
}

// [queue.unsure] The enclosing queue is on the client screen, outside
// the widget. A fragment alone might be any text in a conversation.
#[test]
fn clipped_questions_can_request_a_fresh_view_without_exporting_a_draft() {
    let head = "• Queued follow-up inputs\n\n";
    for fragment in [
        "  Which image goes on the sign? The first",
        "  Which image goes on the sign?\n  private answer",
        "  Which image goes on the sign?\n  › 2. Other",
        "     in a frame\n› 3. Other",
        "  Image\n  › 2. Blue\n  Scroll to read the entire option",
        "  1 of\n  Image\n  › x\n  ente…\n  ⌃]…",
    ] {
        let text = format!("earlier message\n{head}{fragment}");
        let q = read(&text).unwrap_or_else(|| panic!("missing {text:?}"));
        assert!(q.control == Control::Recover(Recovery::Expand));
        assert!(!q.original.contains("private"));
        assert!(!q.original.contains("earlier"));
        assert!(!q.original.contains("›"));
        assert_eq!(
            client_dialog_lines(
                ProviderKind::Codex,
                &text.lines().map(String::from).collect::<Vec<_>>()
            ),
            Some(ClientDialog::Question)
        );
    }
    for other in [
        "  Which image goes on the sign? The first",
        "  Which image goes on the sign?\n  private answer",
        "• Queued follow-up inputs\n\n  ↳ /btw pending message\n    ⇧← edit last queued message",
        "• Queued follow-up inputs\n\n  ? 2 questions\n    ⇧← to answer\n\n› draft\n\n  GPT-6.3-Astra persistent · ~",
        "• Queued follow-up inputs\n\n› Draft\n  ? for shortcuts",
    ] {
        assert!(read(other).is_none(), "{other}");
    }
}

// [queue.person-answers] The person's text can never become a label.
#[test]
fn a_write_in_draft_and_history_search_have_a_way_back() {
    for text in [
        "Size\n\n    1. Large\n  › 2. private\n       second line\n\n  enter submit   ⌃] skip   ⇧→ main prompt",
        "Size\n\n    1. Large\n  › 2. private\n       second line\n\n  enter submit   ⌃] skip\n  ⇧→ main prompt",
        "2 of 2\nSize\n\n    11. Regular\n    12. Large\n  › 13. private\n        reverse-i-search: p  enter accept · esc\n\n  enter submit   ⌃] skip   option 13/13\n  ⇧→ prev question",
    ] {
        let panel = read(text).unwrap();
        assert!(!panel.original.contains("private") && !panel.original.contains("second line"));
        assert!(!panel.body.contains("private") && !panel.body.contains("reverse-i-search"));
        assert!(panel.control != Control::Preview);
        assert!(
            read(&text.replace("enter submit", "f8 submit"))
                .unwrap()
                .control
                == Control::Preview
        );
    }
}

// [queue.unsure] A pasted answer can end with the editor hint. That
// does not make earlier lines of the answer part of the question.
#[test]
fn a_placeholder_at_the_end_of_a_freeform_draft_is_private() {
    let older = "Type your answer\nold reply\n\nWhich folder?\n\nType your answer\n\nenter submit   ⌃] skip   ⇧→ main prompt";
    assert!(read(older).unwrap().control == Control::Text);
    let choices = older.replace("\n\nType your answer\n", "\n\n› 1. Alpha\n  2. Other\n");
    assert!(matches!(
        read(&choices).unwrap().control,
        Control::Choices { .. }
    ));
    for (header, next) in [("", ""), ("  1 of 2\n\n", "   ⇧← next question")] {
        for private in [
            "private first line",
            "1. private",
            "› 1. private",
            "Type your answer",
        ] {
            let panel = format!(
                "• Queued follow-up inputs\n\n{header}  Which folder?\n\n  {private}\n  Type your answer\n\n  enter submit   ⌃] skip   ⇧→ main prompt{next}"
            );
            if let Some(q) = read(&panel) {
                assert!(q.control == Control::Recover(Recovery::Expand));
                assert!(!q.original.contains("private") && !q.body.contains("private"));
            }
            let mut screen = VtScreen::new(20, 120, 0);
            screen.feed(panel.replace('\n', "\r\n").as_bytes());
            let lines = screen.visible_lines();
            assert!(
                vapor_vt::question::read_live_question(ProviderKind::Codex, &screen, &lines)
                    .is_none()
            );
        }
    }
}

// [queue.unsure] Pane projection removes the terminal coordinates
// needed to distinguish pasted answers from Codex's own controls.
#[test]
fn a_split_editor_never_offers_its_draft_to_home_or_ranking() {
    let editor = ["", "", "", "", "", "›", "", "  GPT-6 high · ~"];
    for draft in ["  › 1. Draft", "  Type your answer"] {
        let question = [
            "• Queued follow-up inputs",
            "",
            "  Private title?",
            "",
            draft,
            if draft.contains("Draft") {
                "    2. Other"
            } else {
                ""
            },
            "",
            "  enter submit ⌃] skip ⇧→ main prompt",
        ];
        for (left, right) in [(&editor, &question), (&question, &editor)] {
            let mut screen = VtScreen::new(12, 160, 0);
            for (l, r) in left.iter().zip(right) {
                let line =
                    format!("{l:76}│{r}\r\n").replace("enter submit", "\x1b[1menter\x1b[m submit");
                screen.feed(line.as_bytes());
            }
            let q = vapor_vt::question::read_live_question(
                ProviderKind::Codex,
                &screen,
                &screen.visible_lines(),
            )
            .unwrap();
            assert!(q.control == Control::Preview && q.body.is_empty());
            assert!(q.freeform_editor() && !q.drawn_choice);
            assert!(!q.original.contains("Draft") && !q.original.contains("Private title"));
        }
    }
}

// [queue.changed] A bold pointer above the current panel cannot
// change how the editor verifies its echo, or endorse a menu paste.
#[test]
fn selection_ink_belongs_only_to_the_parsed_row() {
    let start =
        "  \x1b[1m› 1. Older\x1b[22m\r\n\r\n• Queued follow-up inputs\r\n\r\n  Name?\r\n\r\n";
    let end = "\r\n\r\n  \x1b[1menter\x1b[22m submit ⌃] skip ⇧→ main prompt";
    for field in [
        "  \x1b[2mType your answer\x1b[22m",
        "  › 1. Draft\r\n    2. Other",
        "  \x1b[1m› 1. A\x1b[m\r\n    2. Other",
    ] {
        let mut screen = VtScreen::new(96, 80, 0);
        screen.feed(format!("\x1b[82;1H{start}{field}{end}").as_bytes());
        let lines = screen.visible_lines();
        let live = vapor_vt::question::read_live_question(ProviderKind::Codex, &screen, &lines);
        if field.contains("Type your answer") {
            assert!(live.is_some() && live == read_question(ProviderKind::Codex, &lines));
        } else if field.contains("Draft") {
            assert!(live.is_none());
        } else {
            assert!(live.unwrap().drawn_choice);
        }
    }
}

// [queue.changed] A paste may contain a whole earlier queue
// including its heading and a smaller, otherwise valid count.
#[test]
fn a_pasted_queue_cannot_establish_a_change_of_position() {
    let header = "• Queued follow-up inputs\n\n";
    let footer = "enter submit ⌃] skip ⇧→ main prompt ⇧← next question";
    let next = format!("{header}1 of 2\nWhat size?\n\n› 1. Small\n  2. Other\n\n{footer}");
    for earlier in ["", header] {
        let pasted = format!("{earlier}1 of 3\nName?\n\n{next}");
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(pasted.replace('\n', "\r\n").as_bytes());
        let panel = vapor_vt::question::read_live_question(
            ProviderKind::Codex,
            &screen,
            &screen.visible_lines(),
        )
        .unwrap();
        assert!(!panel.drawn_choice);
    }
}

// [queue.unsure] Codex can omit the gap before a freeform
// editor when a long title takes every remaining row.
#[test]
fn a_tight_editor_can_expand_without_exporting_a_draft() {
    let mut screen = VtScreen::new(7, 60, 0);
    for ink in ["", "\x1b[2m"] {
        let text = format!(
            "\x1b[2J\x1b[H  Which address should receive\r\n  the next message?\r\n  {ink}Type your answer\x1b[0m\r\n\r\n  enter submit   ⌃] skip   ⇧→ main prompt\x1b[3;3H"
        );
        screen.feed(text.as_bytes());
        let lines = screen.visible_lines();
        let current = vapor_vt::question::read_live_question(ProviderKind::Codex, &screen, &lines);
        if ink.is_empty() {
            assert!(current.is_none());
        } else {
            let panel = current.expect("missing compact editor");
            assert!(panel.freeform_editor());
            assert!(panel.control == Control::Recover(Recovery::Expand));
            assert!(!panel.original.contains("address") && !panel.body.contains("message"));
        }
    }
}

// [queue.unsure] A blank line in a paste can imitate the spacing
// around an empty editor. Codex dims the hint but not the draft.
#[test]
fn a_paste_cannot_supply_its_own_empty_editor_hint() {
    use vapor_vt::{VtScreen, question::read_live_question};
    for counter in ["", "  1 of 2\r\n\r\n"] {
        let next = if counter.is_empty() {
            ""
        } else {
            "   ⇧← next question"
        };
        for hint in [
            "Type your answer",
            "\x1b[2mType your\x1b[22m answer",
            "\x1b[2mType your answer\x1b[22m",
        ] {
            let mut screen = VtScreen::new(40, 80, 0);
            let first = if counter.is_empty() { 5 } else { 7 };
            let text = format!(
                "\x1b[H• Queued follow-up inputs\r\n\r\n{counter}  Which folder?\r\n\r\n  Second paragraph\r\n\r\n  {hint}\r\n\r\n  enter submit   ⌃] skip   ⇧→ main prompt{next}"
            );
            screen.feed(text.as_bytes());
            // An interrupted draw may leave the cursor on the footer.
            // That position must never certify a pasted paragraph.
            let boundary =
                read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines())
                    .expect("offer a larger view while the hint is ambiguous");
            assert!(boundary.freeform_editor());
            if hint.starts_with("\x1b[2mType your answer") {
                assert!(boundary.control == Control::Text);
            } else {
                assert!(boundary.control == Control::Recover(Recovery::Expand));
                assert!(
                    !boundary.original.contains("paragraph")
                        && !boundary.body.contains("paragraph")
                );
            }
            for row in first..=first + 3 {
                screen.feed(format!("\x1b[{row};3H").as_bytes());
                let lines = screen.visible_lines();
                let live = read_live_question(ProviderKind::Codex, &screen, &lines);
                if hint.starts_with("\x1b[2mType your answer") {
                    assert!(live.unwrap().control == Control::Text);
                } else {
                    assert!(live.is_none());
                }
            }
        }
    }
}

#[test]
fn expanded_forms_hide_history_and_free_text_at_wide_sizes() {
    let base = "• Queued follow-up inputs\n\n  Which folder?\n\n  unsent\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
    let q = read(base).expect("lost the write-in question");
    assert!(q.control == Control::Recover(Recovery::ClearLine));
    assert!(!q.original.contains("unsent"));
    assert!(read(&base.replace("unsent", "unsent\n  another row")).is_none());
    let search=base.replace("  unsent", "    1. Project\n  › 2. My directory\n       reverse-i-search: f  enter accept · esc cancel");
    let q = read(&search).unwrap();
    assert!(q.control == Control::Recover(Recovery::LeaveSearch));
    assert!(!q.original.contains("directory"));
    let short = search.replace("enter accept · esc cancel", "enter acc");
    let q = read(&short).unwrap();
    assert!(q.control == Control::Recover(Recovery::Expand));
    assert!(!q.original.contains("directory"));
    assert!(!q.original.contains("reverse-i-search"));
}

// [queue.unsure] The first row alone can be identical for two labels.
#[test]
fn wrapped_actions_can_be_told_apart() {
    let text = "Image?\n\n  › 1. Keep the\n       first image\n    2. Keep the\n       last image\n    3. Other\n\n  enter submit   ⌃] skip   ⇧→ main prompt";
    let q = read(text).unwrap();
    assert!(
        matches!(q.control,Control::Choices { labels, .. } if labels == ["Keep the first image", "Keep the last image", "Other"])
    );
    for hint in [
        "enter submit ⌃] skip xyz main prompt",
        "enter submit ⌃] skip ⇧→ main prompt extra ⇧→ main prompt",
    ] {
        let draft = format!("Image?\n\n    1. Keep it\n  › 2. private\n\n  {hint}");
        let q = read(&draft).unwrap();
        assert!(q.control == Control::Preview);
        assert!(!q.original.contains("private"));
    }
}

proptest::proptest! {
    #[test]
    fn changing_a_hidden_draft_changes_the_revision_without_publishing_it(
        value in "[a-z]{1,72}", extra in "[a-z]{1,50}", rows in 0usize..7
    ) {
        let private = format!("private-{value}");
        let more="\n       never printed".repeat(rows);
        let raw=format!("Which target?\n\n    1. Desktop\n  › 2. {private}{more}\n\n  enter submit   ⌃] skip   ⇧→ main prompt");
        let panel=read(&raw).unwrap();
        let next=read(&raw.replace(&private,&format!("{private}{extra}"))).unwrap();
        proptest::prop_assert!(panel!=next);
        proptest::prop_assert!(panel.original==next.original);
        proptest::prop_assert!(panel.body==next.body);
        proptest::prop_assert!(!panel.original.contains("private") && !panel.original.contains("never printed"));
        proptest::prop_assert!(!panel.body.contains("private") && !panel.body.contains("never printed"));
        let back = Control::Recover(Recovery::BackToChoices{target:1});
        proptest::prop_assert!(panel.control==back);
    }
}
