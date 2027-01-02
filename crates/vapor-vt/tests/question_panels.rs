// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

// [queue.changed] A partial page counter in the asynchronous queue
// cannot borrow the title or the pending count of a previous request.
#[test]
fn only_the_active_queue_can_supply_a_page_number() {
    for (page, navigation) in [
        ("1 of 2", "⇧→ main prompt ⇧← next question"),
        ("2 of 2", "⇧→ prev question"),
        ("2 of 3", "⇧→ prev question ⇧← next question"),
    ] {
        let body = format!("Current?\n\n› 1. Alpha\n  2. Other\nenter submit ⌃] skip {navigation}");
        for queue in ["", "• Queued follow-up inputs\n\n"] {
            let history = format!("{page}\nOld?\n\n{queue}");
            let form = format!("{history}{page}\n{body}");
            let reader = read(&form).unwrap();
            assert!(matches!(reader.control, Control::Choices { .. }));
            assert!(vapor_vt::question::codex_prompt(&reader.original).starts_with("Current?"));
            for (cut, _) in page.char_indices().skip(1) {
                for ellipsis in ["", "…"] {
                    let part = page[..cut].trim_end();
                    let damaged = format!("{history}{part}{ellipsis}\n{body}");
                    assert!(read(&damaged).is_none(), "{damaged}");
                }
            }
            for part in [
                "1  of 2",
                "1 of  2",
                "1 OF 2",
                "2 of …",
                "2 of 2…",
                "2 of 1",
                "2\nof 2",
                "2 o\nf 2",
                "2 of\n2",
            ] {
                let damaged = format!("{history}{part}\n{body}");
                assert!(read(&damaged).is_none(), "{damaged}");
            }
            // The counter and the navigation keys must describe the same page.
            let wrong = if page == "1 of 2" { "2 of 2" } else { "1 of 2" };
            assert!(read(&format!("{history}{wrong}\n{body}")).is_none());
            if !queue.is_empty() {
                let missing = read(&format!("{history}{body}")).unwrap();
                assert_eq!(missing.pending, None);
                assert!(missing.control == Control::Preview);
                assert!(missing.original.starts_with("Current?"));
            }
            for prompt in ["2 of these options?", "1 of 2 versions?"] {
                let q =
                    read(&form.replace("Current?", prompt)).expect("a number can start a question");
                assert!(vapor_vt::question::codex_prompt(&q.original).starts_with(prompt));
            }
            for hint in ["opt\nion 1/4", "option 3/", "new binding"] {
                let changed = form.replace("skip ", &format!("skip {hint} "));
                assert!(read(&changed).unwrap().control == Control::Preview);
            }
        }
    }
}

// [queue.unsure] The line above the shortcuts can limit the controls
// to a single option, even when the first two choices are visible.
#[test]
fn a_wrapped_position_cannot_make_a_short_list_look_complete() {
    for separator in [" | ", " |\n", "\n", "\n| "] {
        let form = TARGET.replace("tab to", &format!("option 1/4{separator}tab to"));
        assert!(
            read(&form).unwrap().control
                == Control::Window {
                    selected: 1,
                    total: 4
                }
        );
        for position in [
            "Option 3/4",
            "OPTION 3/4",
            "option",
            "option 3/",
            "option 3/4",
            "option 0/1",
            "opt\nion 3/4",
            "option 3/\n4",
        ] {
            let stale = form.replace("option 1/4", position);
            assert!(read(&stale).unwrap().control == Control::Preview, "{stale}");
        }
    }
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

// [queue.first] The client shows a count above its editor. The queue
// heading and any nearby draft are not part of the question.
#[test]
fn collapsed_queue_preserves_count_but_has_no_answers() {
    let text = "• Working (4s · esc to interrupt)\n• Queued follow-up inputs\n  ? 12 questions\n    ⇧← to answer\n\n› Ask Codex to do anything\n\n  GPT-6.3-Astra persistent · ~";
    let panel = read(text).unwrap();
    assert_eq!(panel.original, "12 questions waiting in Codex");
    assert!(panel.control == Control::Reveal);
    let single = text.replace("12 questions", "1 question");
    assert_eq!(
        read(&single).unwrap().original,
        "1 question waiting in Codex"
    );
    assert!(read(&text.replace("12 questions", "2 question")).is_none());
}

fn collapsed(announcement: &str, count: &str) -> String {
    format!(
        "› Check the build\n\n{announcement}\n\n• Working (11s • esc to interrupt)\n\n\
         • Queued follow-up inputs\n  ? {count}\n    ⇧← to answer\n\n› Ask Codex to do anything\n\n  GPT-6.3 Astra persistent · ~/demo"
    )
}

// [queue.first] [queue.unsure] Codex uses a different set of labels
// on Linux. The shortcuts must still describe the same complete form.
#[test]
fn both_codex_key_labels_identify_the_queue_and_the_open_editor() {
    let queue = collapsed("? Which parser?", "1 question");
    let keys = "enter submit ⌃] skip ⇧→ main prompt";
    let menu = "  Which parser?\n\n  › 1. Old\n    2. New\n    3. Other";
    for linux in [false, true] {
        let draw = |s: &str| {
            if linux {
                s.replace('⇧', "shift+").replace('⌃', "^")
            } else {
                s.to_owned()
            }
        };
        let frame = draw(&queue);
        let q = read(&frame).unwrap();
        assert_eq!(q.original, "Which parser?");
        assert!(q.control == Control::Reveal);
        assert!(read(&draw(&queue.replace("    ⇧", "   ⇧"))).is_none());
        assert!(read(&frame.replace("←", "→")).is_none());
        let text = format!("  Which parser?\n\n  Type your answer\n\n  {keys}");
        assert!(read(&draw(&text)).unwrap().control == Control::Text);
        for (position, nav) in [
            ("", ""),
            ("1 of 2\n", " ⇧← next question"),
            ("2 of 3\n", " ⇧← next question"),
            ("3 of 3\n", ""),
        ] {
            let mut form = format!("{position}{menu}\n\n  {keys}{nav}");
            if position.starts_with(['2', '3']) {
                form = form.replace("main prompt", "prev question");
            }
            let q = read(&draw(&form)).unwrap();
            assert!(
                matches!(q.control, Control::Choices { labels, .. } if labels == ["Old", "New", "Other"])
            );
            let broken = draw(&form)
                .replace("prompt", "pr\nompt")
                .replace("question", "que\nstion");
            assert!(read(&broken).unwrap().control == Control::Preview);
        }
        let part = format!(
            "{}\n\n  enter submit ⌃] skip\n  option 1/4 ⇧→ main prompt",
            menu.trim_end_matches("\n    3. Other")
        );
        assert!(matches!(
            read(&draw(&part)).unwrap().control,
            Control::Window {
                selected: 1,
                total: 4
            }
        ));
    }
    let mixed = format!("{menu}\n\n  enter submit ^] skip ⇧→ main prompt");
    assert!(read(&mixed).unwrap().control == Control::Preview);
}

// [queue.unsure] History can fill the editor without any typing, even
// with the exact words Codex shows on an empty line.
#[test]
fn the_queue_shortcut_needs_an_empty_live_prompt() {
    let frame = collapsed("? Which build?", "1 question").replace('\n', "\r\n");
    let mut screen = VtScreen::new(30, 80, 0);
    let row = frame.lines().position(|s| s.starts_with("› Ask")).unwrap() + 1;
    let mut read = |draft: &str, col| {
        let text = frame.replace("Ask Codex to do anything", draft);
        let draw = format!("\x1b[2J\x1b[H{text}\x1b[{row};{col}H");
        screen.feed(draw.as_bytes());
        let panel = vapor_vt::question::read_live_question(
            ProviderKind::Codex,
            &screen,
            &screen.visible_lines(),
        )
        .unwrap();
        assert_eq!(panel.original, "Which build?");
        panel.control
    };
    for hint in [
        "Ask Codex to do anything",
        "Type a message or /command",
        "Ask a follow-up question",
    ] {
        let empty = format!("\x1b[2m{hint}\x1b[22m");
        assert!(read(&empty, 3) == Control::Reveal);
        assert!(read(hint, 3 + hint.len()) == Control::QueuedDraft);
        assert!(read(hint, 3) == Control::QueuedDraft);
        assert!(read(&format!("{empty}\r\n  private"), 3) == Control::QueuedDraft);
        assert!(
            read(&format!("\x1b[2m{}\x1b[22m{}", &hint[..3], &hint[3..]), 3)
                == Control::QueuedDraft
        );
    }
    assert!(read("", 3) == Control::Reveal);
    assert!(read(" ", 4) == Control::QueuedDraft);
}

// [queue.unsure] A recalled message can start like any menu choice.
// Only the verified queue may use that boundary, never prompt delivery.
#[test]
fn a_list_or_reply_cannot_hide_the_queue_or_offer_its_shortcut() {
    let frame = collapsed("? Which build?", "1 question");
    let lines = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
    for draft in [
        "Yes, keep both",
        "No",
        "Allow this",
        "Deny",
        "Approve",
        "Reject",
        "1. compare",
        "[2] compare\n  both versions",
        "Stop and wait",
        "Switch to usage",
        "Buy extra",
        "Upgrade plan",
    ] {
        let text = frame.replace("Ask Codex to do anything", draft);
        let rows = lines(&text);
        assert!(vapor_vt::codex_editor(&rows).is_none(), "{draft}");
        let prompts = vapor_vt::client_prompts(ProviderKind::Codex, &rows);
        assert!(prompts.working_question, "{draft}");
        assert_eq!(prompts.dialog, None);
        let idle = text.replace("• Working (11s • esc to interrupt)", "");
        assert_eq!(
            client_dialog_lines(ProviderKind::Codex, &lines(&idle)),
            Some(ClientDialog::Question)
        );
        for pane in [&text, &idle] {
            let panel = read(pane).expect("queue above the draft");
            assert_eq!(panel.original, "Which build?");
            assert_eq!(panel.body, "Which build?");
            assert!(panel.control == Control::QueuedDraft);
        }
        assert!(read(&text.replace("⇧← to answer", "⇧← to answer\n• Finished.")).is_none());
        assert!(read(text.split("\n  GPT-").next().unwrap()).is_none());
    }
    let menu = frame.replace(
        "Ask Codex to do anything",
        "1. Yes, proceed\n  2. No, cancel\n  Press enter to confirm or esc to cancel",
    );
    assert!(read(&menu).is_none());
    assert_eq!(
        client_dialog_lines(ProviderKind::Codex, &lines(&menu)),
        Some(ClientDialog::Other)
    );
}

// [queue.first] [queue.unsure] A collapsed queue can name the question
// without knowing which pane would receive a shortcut.
#[test]
fn a_single_queue_beside_an_editor_is_read_only() {
    let queue = collapsed("? Which build?", "1 question");
    let other = queue.replace("Which build?", "Which branch?");
    let editor = format!(
        "{}› Private draft\n\n  GPT-6 high · ~",
        "\n".repeat(queue.lines().count() - 3)
    );
    let split = |left: &str, right: &str| {
        left.lines()
            .zip(right.lines())
            .map(|(l, r)| format!("{l:76}│{r}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for text in [split(&editor, &queue), split(&queue, &editor)] {
        let panel = read(&text).expect("one queue");
        assert!(panel.control == Control::Preview);
        assert_eq!(panel.original, "Which build?");
    }
    assert!(read(&split(&queue, &other)).is_none());
}

// [queue.unsure] The client displays a copy of the question above
// the menu too. Only the numbered question is current.
#[test]
fn antigravity_previews_only_the_active_question() {
    let screen = "? Which format?\n? Which platform?\n\nQuestion\n──────────────────────────────\n\nQuestion 2/2: Which platform?\n\n> 1. Linux\n  2. Mac\n  3. Write-in...\n\n  ↑/↓ navigate · ← back · enter submit all · esc skip\nesc to cancel                   ⚑ 1 needs you · alt+[ agents";
    let read = |text: &str| {
        read_question(
            ProviderKind::Antigravity,
            &text.lines().map(String::from).collect::<Vec<_>>(),
        )
    };
    let panel = read(screen).expect("last page");
    assert_eq!(panel.original, "Which platform?");
    assert!(panel.control == Control::Preview);
    let boxes = screen
        .replace("1. Linux", "1. [x] Linux")
        .replace("2. Mac", "2. [ ] Mac")
        .replace("enter submit all", "space toggle · enter submit all");
    assert_eq!(read(&boxes).unwrap().original, "Which platform?");
    let narrow = screen
        .replace("esc to cancel                   ", "esc to can  ")
        .replace("1. Linux", "1. A long name for\nthe Linux build");
    assert_eq!(read(&narrow).unwrap().original, "Which platform?");
    let paragraphs = screen.replace(
        "Which platform?\n\n> 1.",
        "Which platform?\n\nPick one.\n\n> 1.",
    );
    assert_eq!(
        read(&paragraphs).unwrap().original,
        "Which platform?\n\nPick one."
    );
    for indent in ["  ", "    "] {
        let spaced = paragraphs.replace("Pick one.", &format!("{indent}Pick one."));
        assert_eq!(
            read(&spaced).expect("indented paragraph").original,
            "Which platform?\n\nPick one."
        );
    }
    let editing = screen
        .replace("> 1.", "  1.")
        .replace("  3.", "> 3.")
        .replace(
            "↑/↓ navigate · ← back · enter submit all · esc skip",
            "Your answer:\n  Private draft\n\n\n\n  enter submit all · esc back",
        );
    let writing = read(&editing).expect("write-in on page two");
    assert_eq!(writing.original, "Which platform?");
    assert!(writing.control == Control::Preview);
    assert!(!writing.body.contains("Private"));
    for example in [
        "  1. Read the file\n  2. Compare the output",
        "> 1. Keep both\n> 2. Keep one",
        "Question\nPick one.",
        "Question 1 about input/output: which parser?",
    ] {
        let label = format!("Which platform?\n\n{example}");
        for form in [screen, &editing] {
            let text = form.replace(
                "Question 2/2: Which platform?",
                &format!("Question 2/2: {label}"),
            );
            let panel = read(&text).expect("the menu follows the numbered example");
            assert!(panel.control == Control::Preview);
            assert_eq!(
                panel.body,
                label.lines().map(str::trim).collect::<Vec<_>>().join("\n")
            );
            assert!(panel.original.starts_with("Which platform?\n\n"));
            assert!(!panel.original.contains("Linux") && !panel.original.contains("Private"));
            assert!(read(&text.replace("2. Mac", "4. Mac")).is_none());
        }
    }
    // A damaged second heading cannot join new choices to a previous page.
    let damaged = screen.replace("Question\n─", "Question\nx");
    assert!(read(&format!("{screen}\n{damaged}")).is_none());
    for other in [
        "  Your answer:\n  Private draft",
        "> 1. Red\n  2. Blue\n  3. Write-in...",
        "Question 1/2: Earlier?",
        "  ↑/↓ navigate · enter next · esc skip",
    ] {
        let mixed = screen.replace("\n> 1. Linux", &format!("\n{other}\n\n> 1. Linux"));
        assert!(read(&mixed).is_none(), "{other}");
    }
    let paste = editing.replace(
        "Private draft",
        "Private\nQuestion\n──────────────────────────────\n\nQuestion 1/1: Private\n\n> 1. Fake",
    );
    assert!(read(&paste).as_ref() == Some(&writing));
    for changed in [
        screen.replace("2/2", "3/2"),
        screen.replace("2/2", "+2/2"),
        screen.replace("2/2", "02/2"),
        screen.replace("esc to cancel", "esc to cancel something unrelated"),
        screen.replace("Which platform?", ""),
        screen.replace("> 1.", "  1."),
        screen.replace("Write-in...", "Private draft"),
        screen.replace("2. Mac", "3. Mac"),
        editing.replace("Your answer:", "Something else:"),
        editing.replace("> 3.", "  3."),
        screen.replace(
            "↑/↓ navigate · ← back · enter submit all · esc skip",
            "Your answer:\n  Private draft\n\n  enter submit · esc back",
        ),
        format!("{screen}\n> Continue"),
    ] {
        assert!(read(&changed).is_none(), "{changed}");
    }
}

// [queue.first] A slash in the question doesn't make it a page counter.
#[test]
fn a_codex_prompt_can_name_a_path_or_a_fraction() {
    for prompt in [
        "Question about input/output?",
        "Question about input/unanswered?",
        "Question 1/2 next?",
        "Question 1/2 (next)",
        "Question 1/2 (next)?",
    ] {
        let form = TARGET.replace("Which target?", prompt);
        let q = read(&form).expect("question below the counter");
        assert!(q.original.contains(prompt));
        assert!(matches!(q.control, Control::Choices { .. }));
        assert!(read(form.split_once('\n').unwrap().1).is_none());
    }
    // A broken counter must not attach new choices to an earlier prompt.
    let damaged = TARGET.replace("1/1", "3/2");
    assert!(read(&format!("Question 1/1 (1 unanswered)\nOld?\n{damaged}")).is_none());
}

// [queue.changed] [queue.unsure] Never pair a prompt from history with
// today's choices, even if the terminal wraps or clips the countdown.
#[test]
fn a_partial_counter_cannot_attach_new_buttons_to_an_old_prompt() {
    let previous = "Question 1/1 (1 unanswered)\nOld?\n";
    let counter = "Question 1/2 (1 unanswered)";
    let timed = format!("{counter} · auto-resolves in 4s");
    let body = TARGET.split_once('\n').unwrap().1;
    for history in ["", previous] {
        for (end, _) in timed.char_indices().skip("Question 1".len()) {
            let part = timed[..end].trim_end();
            // Without a clock marker this is a complete untimed question.
            if part != counter {
                assert!(
                    read(&format!("{history}{part}\n{body}")).is_none(),
                    "{part:?}"
                );
            }
        }
        for damaged in [
            "Question 1/2 (unansw",
            "Question 1/2 ( 1 unansw",
            "Question 1/2…",
            "Question 1/2 (1 unanswered)\n\n · auto-resolves in 4s",
            "Question 1/2 (1 unanswered) · auto-\nresolves in 90s",
        ] {
            assert!(
                read(&format!("{history}{damaged}\n{body}")).is_none(),
                "{damaged:?}"
            );
        }
        for heading in [counter, &timed] {
            for (cut, _) in heading.char_indices().skip(1) {
                let (left, right) = heading.split_at(cut);
                let panel = read(&format!("{history}{left}\n{right}\n{body}"))
                    .unwrap_or_else(|| panic!("lost {heading:?} at {cut}"));
                assert!(
                    vapor_vt::question::codex_prompt(&panel.original).starts_with("Which target?")
                );
                assert!(!panel.original.contains("Old?"));
                assert_eq!(
                    panel.control == Control::Preview,
                    heading != counter,
                    "cut {cut}"
                );
            }
        }
        let frame = format!("{history}{timed}\n{body}").replace('\n', "\r\n");
        for width in 40..=120 {
            let mut screen = VtScreen::new(24, width, 0);
            screen.feed(frame.as_bytes());
            let rows = screen.visible_lines();
            let prompt = read_question(ProviderKind::Codex, &rows)
                .unwrap_or_else(|| panic!("lost the question at {width}"));
            assert!(prompt.control == Control::Preview, "width {width}");
            assert!(
                vapor_vt::question::codex_prompt(&prompt.original).starts_with("Which target?")
            );
        }
    }
}

// [queue.first] Codex 0.180 prints the questions once above the working
// row. A changing countdown beside the count leaves the same offer.
#[test]
fn a_live_queue_shows_the_questions_without_opening_the_editor() {
    let one = "? Which build should we test?\n\n  • Desktop\n  • Phone";
    let panel = read(&collapsed(one, "1 question")).unwrap();
    assert_eq!(panel.original, "Which build should we test?");
    assert!(panel.control == Control::Reveal);
    for seconds in 1..=20 {
        let count = format!("1 question · {seconds}s");
        assert!(
            read(&collapsed(one, &count)).as_ref() == Some(&panel),
            "{count}"
        );
    }
    let group = "? Which build should we try\n  first?\n\n  • Desktop with\n    shadows\n\n  • Phone\n\n? Which branch?";
    let panel = read(&collapsed(group, "2 questions · 19s")).unwrap();
    assert_eq!(
        panel.original,
        "2 questions\n• Which build should we try first?\n• Which branch?"
    );
    assert!(panel.control == Control::Reveal);
    assert_eq!(panel.pending, Some(2));
}

// [queue.first] Codex prints the same title above and inside the
// queue. Paragraphs within that title are not separate questions.
#[test]
fn a_question_with_paragraphs_keeps_its_first_line() {
    let title = "Which file format?\n\n  Pick one of the following.";
    let options = "  • PNG\n  • SVG";
    let panel = read(&collapsed(&format!("? {title}\n\n{options}"), "1 question")).unwrap();
    assert!(panel.original.starts_with("Which file format?"));
    assert!(panel.control == Control::Reveal);
    let open = format!(
        "  private history\n\n• Queued follow-up inputs\n\n  {title}\n\n  › 1. PNG\n    2. SVG\n    3. Other\n\n  enter submit   ⌃] skip   ⇧→ main prompt"
    );
    let panel = read(&open).unwrap();
    assert!(
        panel
            .original
            .starts_with("Which file format?\n\nPick one of the following.")
    );
    assert!(matches!(panel.control, Control::Choices { .. }));
    assert!(!panel.body.contains("private"));
    let wrapped = open.replace("?\n\n  Pick", "?\n  Pick");
    assert!(
        read(&wrapped)
            .unwrap()
            .original
            .contains("Which file format?\nPick one")
    );
    let earlier = open.replace("• Queued follow-up inputs", "• Earlier output");
    assert!(
        !read(&earlier)
            .unwrap()
            .original
            .contains("Which file format?")
    );
}

// [queue.first] Codex 0.180 renders Markdown lists above a menu or
// editor. The examples must never replace the prompt or become buttons.
#[test]
fn the_last_field_follows_the_examples_in_a_codex_prompt() {
    use vapor_vt::question::{codex_prompt, read_live_question};
    let title = "Which parser should stay?";
    let queue = "• Queued follow-up inputs\n\n";
    for prose in [
        "  1. Read it\n  2. Compare it",
        "  • Read it\n  • Compare it",
        "  • Read it\n  • Compare it\n\n  Explain why.",
        "  1. Read it\n      • One file\n\n  2. Compare it",
        "  • Read it\n      • One file",
        "      let x = 1;",
        "  1. Read it\n  2. Compare it\n\n  Explain why.",
    ] {
        for buttons in ["", "\n\n  • Old\n  • New"] {
            let shown = collapsed(&format!("\n? {title}\n\n{prose}{buttons}"), "1 question");
            let panel = read(&shown).unwrap();
            assert_eq!(panel.original, title);
            assert!(panel.control == Control::Reveal);
        }
        for (counter, next) in [("", ""), ("  1 of 2\n", " ⇧← next question")] {
            for field in [
                "  \x1b[2mType your answer\x1b[m",
                "  \x1b[1m› 1. Old\x1b[m\n    2. New\n    3. Other",
                "    1. Old\n  \x1b[1m› 2. New\x1b[m\n    3. Other",
            ] {
                let form = format!(
                    "{queue}{counter}  {title}\n\n{prose}\n\n{field}\n\n  enter submit ⌃] skip ⇧→ main prompt{next}"
                );
                let mut screen = VtScreen::new(40, 80, 0);
                screen.feed(form.replace('\n', "\r\n").as_bytes());
                let rows = screen.visible_lines();
                let q = read_live_question(ProviderKind::Codex, &screen, &rows).unwrap();
                assert!(codex_prompt(&q.original).starts_with(title));
                assert!(
                    q.original
                        .contains(prose.trim_start().lines().next().unwrap())
                );
                if field.contains("Type your answer") {
                    assert!(q.control == Control::Text);
                } else {
                    assert!(q.choice_prompt().unwrap().contains(title));
                    assert!(
                        matches!(q.control, Control::Choices { labels, .. } if labels == ["Old", "New", "Other"])
                    );
                }
            }
        }
    }
    for detail in ["\n  1. Read it", "\n\n    1. Read it\n    2. Compare it"] {
        let form = format!(
            "  Question 1/1 (1 unanswered)\n  {title}{detail}\n\n  › 1. Old\n    2. New\n\n  tab to add notes | enter to submit answer | esc to interrupt"
        );
        let panel = read(&form).unwrap();
        assert!(panel.choice_prompt().unwrap().contains("Read it"));
        assert!(
            matches!(panel.control, Control::Choices { labels, .. } if labels == ["Old", "New"])
        );
    }
}

// [queue.first] Opening notes changes the shortcut and leaves the
// numbered list in place. A plain text field has no options at all.
#[test]
fn numbered_examples_stay_in_the_prompt_when_codex_opens_an_editor() {
    use vapor_vt::question::read_live_question;

    let prompt = "  Question 1/1 (1 unanswered)\n  Which parser?\n\n  1. Read it\n  2. Compare it";
    for (menu, selected) in [("  › 1. Old\n    2. New", 1), ("    1. Old\n  › 2. New", 2)] {
        for rule in ["", "  ────────────\n"] {
            let notes = format!(
                "{prompt}\n\n{menu}\n{rule}  › Add notes\n{rule}  tab or esc to clear notes | enter to submit answer"
            );
            let q = read(&notes).unwrap();
            assert!(q.control == Control::Notes { selected });
            assert!(q.choice_prompt().unwrap().ends_with("2. Compare it"));
            assert!(read(&notes.replace("Add notes", "3. Private draft")).is_none());

            let mut screen = VtScreen::new(30, 80, 0);
            screen.feed(notes.replace('\n', "\r\n").as_bytes());
            let q = read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines());
            assert!(q.is_none_or(|q| q.control == Control::Preview));
        }
    }
    let window = format!(
        "{prompt}\n\n    2. New\n  › 3. Both\n\n  option 3/3 | tab to add notes | enter to submit answer | esc to interrupt"
    );
    let q = read(&window).unwrap();
    assert!(matches!(
        q.control,
        Control::Window {
            selected: 3,
            total: 3
        }
    ));
    assert!(q.choice_prompt().unwrap().ends_with("2. Compare it"));
    assert!(read(&window.replace("3/3", "2/3")).unwrap().control == Control::Preview);

    let text = format!(
        "{prompt}\n\n  › Type your answer (optional)\n\n  enter to submit answer | esc to interrupt"
    );
    let q = read(&text).unwrap();
    assert!(q.control == Control::Text);
    assert!(q.choice_prompt().is_none());
    assert!(q.original.contains("2. Compare it"));
    assert!(read(&text.replace("Type your answer (optional)", "1. Private draft")).is_none());
}

// [queue.unsure] Each shortcut may occupy its own line. Losing the
// option count can turn a clipped menu into a different, complete one.
#[test]
fn a_window_keeps_its_position_when_every_shortcut_wraps() {
    let body = "  Which parser?\n\n  › 1. Old\n    2. New";
    for separator in [" | ", "\n  "] {
        for next in [" | ", "\n  "] {
            let footer = format!(
                "  option 1/4{separator}tab to add notes{next}enter to submit answer\n  esc to interrupt"
            );
            let menu = format!("  Question 1/1 (1 unanswered)\n{body}\n\n{footer}");
            let q = read(&menu).unwrap();
            assert!(
                matches!(
                    q.control,
                    Control::Window {
                        selected: 1,
                        total: 4
                    }
                ),
                "{menu}"
            );
            let wrong = menu.replace("option 1/4", "option 2/4");
            assert!(read(&wrong).unwrap().control == Control::Preview);
            let clipped = menu.strip_suffix("\n  esc to interrupt").unwrap();
            assert!(read(clipped).unwrap().control == Control::Recover(Recovery::Expand));
            for page in ["⌥pgup/⌥pgdn", "alt+pgup/alt+pgdn"] {
                let frame = format!("  page 1/3 · Q1/1\n{body}\n\n  {page} to page\n{footer}");
                let q = read(&frame).unwrap();
                assert!(q.control == Control::Recover(Recovery::Expand));
                assert!(q.choice_prompt().is_none());
                let clipped = frame.strip_suffix("\n  esc to interrupt").unwrap();
                assert!(read(clipped).unwrap().control == Control::Recover(Recovery::Expand));
            }
        }
    }
}

// [queue.unsure] A short editor can drop the submit key and the
// first choices. It can request more room, never submit this draw.
#[test]
fn notes_below_a_scrolled_menu_can_only_ask_for_more_space() {
    use vapor_vt::question::read_live_question;
    for end in [
        "",
        " | enter to submit answer",
        "\n  enter to submit answer",
    ] {
        for sep in [" | ", "\n  "] {
            for (heading, hint) in [
                ("Question 1/1 (1 unanswered)", ""),
                ("page 1/2 · Q1/1", "  ⌥pgup/⌥pgdn to page\n"),
            ] {
                let screen = format!(
                    "  \x1b[2m{heading}\x1b[m\n  Which parser?\n\n    2. New\n  › 3. None of the above  Optionally, add details in notes (tab)\n  ────────────\n  › Add notes\n  ────────────\n{hint}  option 3/3{sep}tab or esc to clear notes{end}"
                );
                let live = |frame: &str| {
                    let mut vt = VtScreen::new(22, 120, 0);
                    vt.feed(frame.replace('\n', "\r\n").as_bytes());
                    read_live_question(ProviderKind::Codex, &vt, &vt.visible_lines())
                };
                let q = live(&screen).expect("short notes editor");
                assert_eq!(q.original, "Which parser?");
                assert!(q.body.is_empty() && q.control == Control::Recover(Recovery::Expand));
                let hidden = screen.replace("Add notes", "Private plan");
                assert!(live(&hidden).is_none_or(|q| !q.original.contains("Private")
                    && !q.body.contains("Private")
                    && q.control == Control::Recover(Recovery::Expand)));
                for changed in [
                    screen.replace("option 3/3", "option 2/3"),
                    screen.replace("\x1b[2m", ""),
                ] {
                    assert!(live(&changed).is_none_or(|q| q.control == Control::Preview));
                }
            }
        }
    }
}

// [queue.first] Once option ten appears, the description still has
// one fixed column. Its distance from the label changes by a cell.
#[test]
fn double_digit_choices_keep_the_description_out_of_the_button() {
    let mut form = "  Question 1/1 (1 unanswered)\n  Which number?\n\n".to_owned();
    for n in 1..=9 {
        form.push_str(&format!("    {n}. Pick {n}              Example.\n"));
    }
    form.push_str("  › 10. None of the above  Optionally, add details in notes (tab)\n\n  tab to add notes | enter to submit answer | esc to interrupt");
    let Control::Choices { labels, .. } = read(&form).unwrap().control else {
        panic!("menu")
    };
    assert_eq!(labels.len(), 10);
    assert_eq!(labels[0], "Pick 1");
    assert_eq!(labels[9], "None of the above");
}

// [queue.first] [queue.unsure] A complete menu beside a partial prompt
// cannot authorize an answer. A later page cannot supply the first line.
#[test]
fn paged_codex_questions_ask_for_space_before_offering_answers() {
    use vapor_vt::question::read_live_question;
    let live = |frame: &str| {
        let mut screen = VtScreen::new(24, 120, 0);
        screen.feed(frame.replace('\n', "\r\n").as_bytes());
        read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines())
    };
    for key in ["⌥pgup/⌥pgdn", "alt+pgup/alt+pgdn"] {
        for (header, paging) in [
            (
                String::from("page 1/3 · Q2/2"),
                format!("  {key} to page\n"),
            ),
            (
                format!("Question 2/2 (2 unanswered) · page 1/3 ({key})"),
                String::new(),
            ),
        ] {
            let title = format!(
                "› Earlier message\n\n  \x1b[2m{header}\x1b[m\n  Which parser?\n\n  1. Example"
            );
            for end in [
                format!(
                    "\n\n{paging}  tab to add notes | enter to submit all | ←/→ to navigate questions | esc to interrupt"
                ),
                format!(
                    "\n  ────────────\n  › Private note\n  ────────────\n{paging}  tab or esc to clear notes | enter to submit answer"
                ),
            ] {
                let panel = format!("{title}\n\n  › 1. Old\n    2. New{end}");
                let q = live(&panel).unwrap();
                assert!(q.kind == Kind::Request && q.control == Control::Recover(Recovery::Expand));
                assert_eq!(q.original, "Which parser?");
                assert!(q.body.is_empty() && q.choice_prompt().is_none());
                let next = live(&panel.replace("1/3", "2/3")).unwrap();
                assert!(next.control == Control::Recover(Recovery::Expand));
                assert!(!next.original.contains("parser") && !next.original.contains("Private"));
                for invalid in [
                    panel.replace(key, "unrelated"),
                    panel.replace("\x1b[2m", ""),
                    panel.replace("1/3", "4/3"),
                    panel.replace("  › 1.", "    1."),
                    format!("{panel}\n› Ask Codex to do anything"),
                ] {
                    assert!(live(&invalid).is_none(), "{invalid:?}");
                }
            }
        }
    }
}

// [queue.unsure] A paste can imitate the last block of a question.
// Neither a fake menu nor a placeholder can publish the draft above it.
#[test]
fn examples_cannot_certify_a_pasted_field() {
    use vapor_vt::question::read_live_question;
    for field in ["  Type your answer", "  › 1. Old\n    2. Other"] {
        for ink in ["", "\x1b[1m"] {
            let mut screen = VtScreen::new(40, 80, 0);
            let form = format!(
                "• Queued follow-up inputs\n\n  Which parser?\n\n  1. private draft\n\n{field}\n\n  {ink}enter\x1b[m submit ⌃] skip ⇧→ main prompt"
            );
            screen.feed(form.replace('\n', "\r\n").as_bytes());
            let panel = read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines());
            if let Some(q) = panel {
                assert!(q.control == Control::Recover(Recovery::Expand));
                assert!(!q.original.contains("private") && !q.body.contains("private"));
            }
        }
    }
}

// [queue.first] Codex 0.180 leaves two empty rows after the person's
// message. With a free-text question there are no bullets at the end.
#[test]
fn a_free_text_queue_keeps_the_marked_paragraph_after_a_new_message() {
    for (next, count) in [("", "1 question"), ("\n\n? Which build?", "2 questions")] {
        let text = collapsed(
            &format!("\n? Which format?\n\n  More context.\n  Private words.{next}"),
            count,
        );
        let panel = read(&text).unwrap();
        assert!(panel.control == Control::Reveal);
        assert!(panel.original.contains("Which format?"));
        assert_eq!(panel.original.contains("Which build?"), !next.is_empty());
        for value in [&panel.original, &panel.body] {
            assert!(!value.contains("More") && !value.contains("Private"));
        }
        let wrapped = text.replace(
            "› Check the build",
            "› Check the build\n  for our release\n  on every target.",
        );
        let same = read(&wrapped).unwrap();
        assert_eq!(same.original, panel.original);
        assert_eq!(same.body, panel.body);
        for ambiguous in [
            wrapped.replace("› Check the build", "• Earlier output"),
            wrapped.replace("  for our release", "  • In an option"),
            wrapped.replace("  on every target.", "  › In the editor"),
            text.replace("› Check the build", "• Earlier output"),
            text.replace("\n\n\n?", "\n\n?"),
            text.replace("More context.", "› Draft"),
            text.replace("Private words.", "? Maybe another question"),
        ] {
            assert!(!read(&ambiguous).unwrap().original.contains("Which format?"));
        }
    }
}

// [queue.unsure] A redraw can put another field directly below the
// announcement. Indentation alone can't make it part of the question.
#[test]
fn a_wrapped_queue_title_stops_at_another_field() {
    let wrap = |line: &str| {
        let text = collapsed(&format!("? Which build?\n  {line}"), "1 question");
        read(&text).unwrap()
    };
    for line in [
        "› Private words",
        "↳ Private words",
        "? Another",
        "? 1 question",
        "reverse-i-search:Private words",
        "Type your answer",
        "1. Entry",
        "2 of 2",
        "• Option",
    ] {
        let panel = wrap(line);
        assert_eq!(panel.original, "1 question waiting in Codex", "{line}");
        assert_eq!(panel.body, panel.original);
        assert!(panel.control == Control::Reveal);
    }
    let panel = wrap("Try /bin/sh at 1/2 size.");
    assert_eq!(panel.original, "Which build? Try /bin/sh at 1/2 size.");
}

// [queue.unsure] Never fish a question out of a draft, ordinary history,
// an option, or the tail of a group with an inconsistent count.
#[test]
fn an_uncertain_queue_keeps_only_the_count() {
    for text in [
        "? Old question?\n\n• Later output",
        "› ? draft",
        "  ? indented",
        "? One?\n\n? Two?",
        "? One?\n\n  private text",
        "? One?\n\n  • Desktop\n  unrelated note",
        "? One?\n\n  • Desktop\n\n  unrelated paragraph",
        "? One?\n\n    1. Unselected answer\n\n  • Desktop",
        "? Which \u{202e}build?",
        "? Which\n  build\u{0007}?",
        "? ",
    ] {
        let panel = read(&collapsed(text, "1 question")).unwrap();
        assert_eq!(panel.original, "1 question waiting in Codex", "{text}");
        assert!(panel.control == Control::Reveal);
    }
    // A short pane can fit just the second question of two.
    let panel = read(&collapsed(
        "? Which build?\n\n  • Mac\n  • Linux",
        "2 questions",
    ))
    .unwrap();
    assert_eq!(panel.original, "2 questions waiting in Codex");
    assert!(panel.control == Control::Reveal);
    for suffix in [
        " · 1m",
        " · 01s",
        " · -1s",
        " · 3s more",
        " · 2s · 1s",
        " · s",
    ] {
        assert!(read(&collapsed("? Which?", &format!("1 question{suffix}"))).is_none());
    }
}

// [queue.first] [queue.unsure] Codex draws a mode on the right. The
// left side can shrink to one shortcut or disappear with a draft.
#[test]
fn a_plan_badge_keeps_the_queue_and_leaves_the_draft_alone() {
    for (shift, cycle) in [("⇧", "⇧tab"), ("shift+", "shift+tab")] {
        let base = collapsed("? Which parser?", "1 question")
            .replace('⇧', shift)
            .replace("persistent", "medium");
        for status in [
            "← for agents     Plan mode · ⚠ 1 · f2",
            "← for agents          Plan mode · ⚠ 1 warning · f2 to view",
            "← for agents · ? for shortcuts Plan mode · ⚠ 1 warning · f2 to view",
            "Plan mode",
            &format!("Plan mode ({cycle} to cycle)"),
        ] {
            let frame = format!("{base}\n  {status}");
            let panel = read(&frame).unwrap_or_else(|| panic!("missed {status}"));
            assert_eq!(panel.original, "Which parser?");
            assert!(panel.control == Control::Reveal);
            assert!(read(&format!("{frame} · enter to confirm")).is_none());
            assert!(read(&format!("{frame}\n• Finished.")).is_none());
        }
        let mut vt = VtScreen::new(24, 61, 0);
        let mut view = |draft: &str, status: &str| {
            let page = base.replace("Ask Codex to do anything", draft);
            let draw = format!("\x1b[2J\x1b[H{page}\n  {status}").replace('\n', "\r\n");
            vt.feed(draw.as_bytes());
            let panel = vapor_vt::question::read_live_question(
                ProviderKind::Codex,
                &vt,
                &vt.visible_lines(),
            )
            .unwrap();
            assert_eq!(panel.original, "Which parser?");
            assert!(!panel.body.contains("Private"));
            panel.control
        };
        let empty = "\x1b[2mAsk Codex to do anything\x1b[m";
        let ready = "← for agents          Plan mode · ⚠ 1 warning · f2 to view";
        assert!(view(empty, ready) == Control::Reveal);
        assert!(
            view("Private draft", "tab to queue message        Plan mode") == Control::QueuedDraft
        );
        assert!(view(empty, ready) == Control::Reveal);
        for invalid in [
            "Not Plan mode",
            "∞ Plan mode",
            "← for agentsPlan mode",
            "← for agents  Plan mode · ⚠ 1 approval",
            "← for agents  Plan mode (enter to send)",
            "tab to queue message   Plan mode · review",
        ] {
            assert!(read(&format!("{base}\n  {invalid}")).is_none(), "{invalid}");
        }
    }
}

// [queue.first] Codex 0.180 can omit the infinity sign in the status
// row. At 40 columns only the number of warnings fits on the right.
#[test]
fn a_finished_persistent_footer_keeps_the_live_queue() {
    let panel = |hint: &str| {
        let text = format!(
            "• Working (4s • esc to interrupt)\n\n• Queued follow-up inputs\n  ? 1 question\n    ⇧← to answer\n\
             ────────────────────────────────────────\n› Ask Codex to do anything\n\
             ────────────────────────────────────────\n  GPT-6.3 Astra persistent · ~/demo\n  {hint}"
        );
        read(&text)
    };
    for hint in [
        "← for agents   ∞  Persistent (0s)",
        "← for agents    Persistent (0s) | ⚠ 1",
        "← for agents   Persistent (1m 02s) | ⚠ 1 warning · f2 to view",
        "← for agents | ? for shortcuts     Persistent (0s) | ⚠ 2 warnings · f2 to view",
        "← for agents | ? for shortcuts     Persistent (2s)",
    ] {
        let queue = panel(hint).unwrap_or_else(|| panic!("missed {hint}"));
        assert_eq!(queue.pending, Some(1));
        assert!(queue.control == Control::Reveal);
        assert!(panel(&format!("{hint} | enter to confirm")).is_none());
    }
    for hint in [
        "← for agents    Persistent (confirm) | ⚠ 1",
        "← for agents    Persistent (1s) | ⚠ words",
        "← for agents    Persistent (1s) | ⚠ 1 approval",
        "Other words    Persistent (1s)",
    ] {
        assert!(panel(hint).is_none(), "{hint}");
    }
}

proptest::proptest! {
    // [queue.unsure] A private editor can redraw as the client types.
    // Packet boundaries and the contents of the editor must not affect
    // the public prompt, its version or the set of allowed keys.
    #[test]
    fn read_only_questions_ignore_the_write_in(
        draft in "[a-zA-Z0-9 ?.:/>]{1,32}",
        chunk in 1usize..80,
    ) {
        let cases = [
            (ProviderKind::ClaudeCode, "  Ask  Format   Target   Submit\n\n  Which platform?\n    1. Mac\n    2. Linux\n  ❯ 3. Private DRAFT\n\n  ↑/↓ to navigate · enter to submit · ctrl+g to edit in Vim · esc to cancel"),
            (ProviderKind::Antigravity, "Question\n────────────────────────────────────────\n\nQuestion 2/2: Which platform?\n\n  1. Mac\n  2. Linux\n> 3. Write-in...\n\n  Your answer:\n  Private DRAFT\n\n\n\n  enter submit all · esc back\nesc to cancel                   ⚑ 1 needs you · alt+[ agents"),
        ];
        for (client, text) in cases {
            let render = |draft: &str, chunk| {
                let mut screen = VtScreen::new(30, 80, 0);
                let bytes = text.replace("DRAFT", draft).replace('\n', "\r\n");
                for part in bytes.as_bytes().chunks(chunk) {
                    screen.feed(part);
                }
                let lines = vapor_vt::client_rows(client, &screen);
                vapor_vt::question::read_live_question(client, &screen, &lines)
            };
            let panel = render(&draft, chunk).expect("the public question");
            proptest::prop_assert!(panel.control == Control::Preview);
            proptest::prop_assert_eq!(&panel.original, "Which platform?");
            proptest::prop_assert!(!panel.body.contains("Private"));
            proptest::prop_assert!(Some(panel) == render("a different draft", 512));
        }
    }

    // [queue.first] Split the live title, options, timer, and draft at
    // arbitrary byte boundaries, including in the middle of the shortcut.
    #[test]
    fn queue_text_is_independent_of_drafts_and_packet_boundaries(
        word in "[a-zA-Z]{1,16}",
        draft in "[a-zA-Z0-9 ?]{1,24}",
        choices in 0..5usize,
        paragraph in proptest::bool::ANY,
        seconds in 1..=20u8,
        linux in proptest::bool::ANY,
        chunk in 1usize..80,
    ) {
        let mut text = format!("? Which version of\n  {word}?");
        if paragraph {
            text.insert(0, '\n');
            text.push_str("\n\n  More context.");
        }
        for n in 0..choices {
            text.push_str(&format!("\n\n  • Version {n}\n    continued"));
        }
        let bytes = collapsed(&text, &format!("1 question · {seconds}s"))
            .replace("⇧←", if linux { "shift+←" } else { "⇧←" })
            .replace("Ask Codex to do anything", &format!("draft {draft}"))
            .replace('\n', "\r\n");
        let mut screen = VtScreen::new(40, 80, 0);
        for part in bytes.as_bytes().chunks(chunk) {
            screen.feed(part);
        }
        let panel = vapor_vt::question::read_live_question(
            ProviderKind::Codex, &screen, &screen.visible_lines()
        ).unwrap();
        proptest::prop_assert_eq!(panel.original, format!("Which version of {word}?"));
        proptest::prop_assert!(panel.control == Control::QueuedDraft);
    }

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
    assert!(matches!(first.control, Control::Choices { .. }));
    let wrapped = TARGET.replace("(1 unanswered)", "(1 unans\nwered)");
    assert!(read(&wrapped).unwrap() == read(TARGET).unwrap());

    // A split timer is read-only. A tick must not look like a new prompt.
    for (cut, _) in text.lines().next().unwrap().char_indices().skip(1) {
        let mut split = text.clone();
        split.insert(cut, '\n');
        let mut tick = text.replace("20s", "19s");
        tick.insert(cut, '\n');
        let preview = read(&split).unwrap_or_else(|| panic!("split at {cut}"));
        assert!(preview.control == Control::Preview);
        assert_eq!(preview.original, first.original);
        assert!(read(&tick).unwrap() == preview);
    }
    assert!(read(&text.replace("1m 20s", "6s")).unwrap().control == Control::Preview);
    assert!(matches!(
        read(&text.replace("1m 20s", "7s")).unwrap().control,
        Control::Choices { .. }
    ));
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

// [queue.unsure] The last line of a paste can spell a complete hint.
// The editor indents its continuation. Only the client's shortcut
// starts at the same margin as the counter, without an intervening gap.
#[test]
fn an_editor_cannot_supply_the_first_line_of_the_shortcuts() {
    for more in ["", "    2. Another line\n"] {
        for gap in ["", "\n", "   \n"] {
            for draft in [
                "tab to add notes",
                "tab  to add notes",
                "tab to add no\n    tes",
                "option 1/4 | tab to add notes",
            ] {
                let form = format!(
                    "  Question 1/1 (1 unanswered)\n  Which target?\n\n  › 1. Private draft\n{more}    {draft}\n{gap}  enter to submit answer | esc to interrupt"
                );
                assert!(read(&form).is_none(), "exported a draft in {form:?}");
                for cols in [40, 60, 80, 120] {
                    let mut screen = VtScreen::new(24, cols, 0);
                    screen.feed(form.replace('\n', "\r\n").as_bytes());
                    let live = vapor_vt::question::read_live_question(
                        ProviderKind::Codex,
                        &screen,
                        &screen.visible_lines(),
                    );
                    assert!(live.is_none(), "exported a draft in {form:?} at {cols}");
                }
            }
        }
    }
    // A multiline paste can include its own matching counter and margin.
    // The actual submit shortcut still starts to the left of that paste.
    for first in [
        "tab to add notes",
        "tab to add no\n    tes",
        "option 1/4 | tab to add notes",
    ] {
        let fake = format!(
            "  Question 1/1 (1 unanswered)\n  Which build?\n  › Draft\n    Question 1/1 (1 unanswered)\n    Private?\n    › 1. Red\n      2. Blue\n    {first}\n  enter to submit answer | esc to interrupt"
        );
        assert!(read(&fake).is_none());
        assert!(read(&fake.replace("  enter to submit", "  en\n  ter to submit")).is_none());
    }
    let narrow = TARGET.replace(" | ", "\n");
    assert!(read(&narrow.replace("notes\nenter", "notes\n\nenter")).is_none());
    assert!(read(&narrow.replace("  2. Phone\n", "")).is_none());
}

// [queue.first] [queue.unsure] Keep the asynchronous page, but do not
// authorize a key when a hard wrap has cut one of the client's words.
#[test]
fn a_wrapped_queue_hint_can_identify_a_question_without_enabling_input() {
    for (counter, navigation) in [
        ("", "⇧→ main prompt"),
        ("1 of 2\n", "⇧→ main prompt ⇧← next question"),
        ("2 of 2\n", "⇧→ prev question"),
        ("2 of 3\n", "⇧→ prev question ⇧← next question"),
    ] {
        let hint = format!("enter submit ⌃] skip {navigation}");
        for (cut, _) in hint.char_indices().skip(1) {
            let (left, right) = hint.split_at(cut);
            let form = format!(
                "1 of 2\nOld?\n\n• Queued follow-up inputs\n\n{counter}Which target?\n\n› 1. Alpha\n  2. Other\n{left}\n{right}"
            );
            let panel = read(&form).unwrap_or_else(|| panic!("lost {hint:?} at {cut}"));
            assert!(vapor_vt::question::codex_prompt(&panel.original).starts_with("Which target?"));
            let draft = read(&form.replace("2. Other", "2. Private draft")).unwrap();
            assert!(!draft.original.contains("Private") && !draft.body.contains("Private"));
            if left.ends_with(char::is_alphabetic) && right.starts_with(char::is_alphabetic) {
                assert!(panel.control == Control::Preview && draft.control == Control::Preview);
            }
        }
    }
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

// [queue.unsure] The first and last lines of a paste can both look
// like empty editors. Neither makes the intervening rows public.
#[test]
fn only_the_final_row_can_mark_an_empty_codex_editor() {
    let answer = "› Type your answer (optional)";
    let notes = "› Add notes";
    for (choices, marker, hint) in [
        ("", answer, "enter to submit answer | esc to interrupt"),
        (
            "  › 1. Desktop\n    2. Phone\n",
            notes,
            "tab or esc to clear notes | enter to submit answer",
        ),
    ] {
        let top = format!("  Question 1/1 (1 unanswered)\n  Which target?\n\n{choices}");
        let end = format!("\n  ────────────\n\n  {hint}");
        let empty = format!("{top}  {marker}{end}");
        assert!(matches!(
            read(&empty).unwrap().control,
            Control::Text | Control::Notes { .. }
        ));
        for first in [answer, notes] {
            for margin in ["  ", "    "] {
                let form = format!("{top}  {first}\n    Private draft\n{margin}{marker}{end}");
                assert!(read(&form).is_none(), "{form:?}");
                for cols in [40, 60, 80, 120] {
                    let mut screen = VtScreen::new(24, cols, 0);
                    screen.feed(form.replace('\n', "\r\n").as_bytes());
                    let live = vapor_vt::question::read_live_question(
                        ProviderKind::Codex,
                        &screen,
                        &screen.visible_lines(),
                    );
                    assert!(live.is_none(), "{form:?} at {cols}");
                }
            }
        }
    }
    // A clipped list can lose its selected row. A numbered paste
    // followed by an indented placeholder cannot supply it.
    let clipped = "  Question 1/1 (1 unanswered)\n  Which target?\n    1. Desktop\n  › 2. Private draft\n    › Add notes\n  tab or esc to clear notes | enter to submit answer";
    assert!(read(clipped).is_none());
}

// [queue.unsure] Codex keeps the pointer bold even when the person
// types the exact words of the hint. Only the empty hint is dim.
#[test]
fn typing_the_placeholder_retires_the_empty_editor() {
    for (choices, hint, keys) in [
        (
            "",
            "Type your answer (optional)",
            "enter to submit answer | esc to interrupt",
        ),
        (
            "  › 1. Desktop\r\n    2. Phone\r\n",
            "Add notes",
            "tab or esc to clear notes | enter to submit answer",
        ),
    ] {
        for cols in [40, 60, 80, 120] {
            let mut screen = VtScreen::new(24, cols, 0);
            let read = |screen: &VtScreen| {
                vapor_vt::question::read_live_question(
                    ProviderKind::Codex,
                    screen,
                    &screen.visible_lines(),
                )
                .unwrap()
            };
            let keys = keys.replace(" | ", "\r\n  ");
            let form = format!(
                "  Question 1/1 (1 unanswered)\r\n  Which target?\r\n{choices}  \x1b[1m›\x1b[22m \x1b[2m{hint}\x1b[22m\r\n  ────────────\r\n  {keys}"
            );
            screen.feed(form.as_bytes());
            let empty = read(&screen);
            assert!(matches!(
                empty.control,
                Control::Text | Control::Notes { .. }
            ));
            let row = 3 + choices.lines().count();
            for ink in ["\x1b[2m", ""] {
                let last = hint.chars().last().unwrap();
                screen.feed(format!("\x1b[{row};5H{ink}{hint}\x1b[22m\x08{last}").as_bytes());
                let draft = read(&screen);
                assert!(draft.control == Control::Preview);
                assert!(draft.original.contains("Which target?"));
                assert!(!draft.original.contains(hint) && !draft.body.contains(hint));
            }
        }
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

// [queue.unsure] A line ending in the middle of a key hint is still
// evidence of a question. It must not turn a draft into a choice.
#[test]
fn hard_wrapped_submit_hints_keep_the_prompt_and_hide_the_draft() {
    let choice = "› 1. Desktop\n  2. Phone";
    let text = "› Type your answer (optional)";
    let notes = "› 1. Desktop\n  2. Phone\n› Add notes";
    let counter = "Question 1/2 (1 unanswered)";
    for (body, hint) in [
        (
            choice,
            "tab to add notes | enter to submit answer | esc to interrupt",
        ),
        (
            choice,
            "tab to add notes | enter to submit answer | ←/→ to navigate questions | esc to interrupt",
        ),
        (
            choice,
            "tab to add notes | enter to submit all | ←/→ to navigate questions | esc to interrupt",
        ),
        (
            choice,
            "tab to add notes | enter to submit all | ⌃p / ⌃n change question | esc to interrupt",
        ),
        (text, "enter to submit answer | esc to interrupt"),
        (notes, "tab or esc to clear notes | enter to submit answer"),
    ] {
        for (cut, _) in hint.char_indices().skip(1) {
            let (left, right) = hint.split_at(cut);
            let form = format!("{counter}\nWhich target?\n{body}\n{left}\n{right}");
            let q = read(&form).unwrap_or_else(|| panic!("lost {hint:?} at {cut}"));
            assert!(vapor_vt::question::codex_prompt(&q.original).starts_with("Which target?"));
            if left.ends_with(char::is_alphabetic) && right.starts_with(char::is_alphabetic) {
                assert!(q.control == Control::Preview, "split {hint:?} at {cut}");
            }
            if body != choice {
                let draft = form
                    .replace("Type your answer (optional)", "1. Private draft")
                    .replace("Add notes", "3. Private draft");
                assert!(
                    read(&draft).is_none(),
                    "published editor for {hint:?} at {cut}"
                );
            }
        }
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

// [queue.first] [queue.unsure] Codex wraps each of the two columns
// independently. The rows of the description stay in the open form.
#[test]
fn numbered_buttons_keep_the_words_under_the_label() {
    let options = "  › 1. Keep the current    Use the
       version of the      selected
       file on the server  version of
                           the file.
    2. Keep the current    Use the
       version of the      selected
       file on the client  version of
                           the file.
    3. None of the above   Optionally,
                           add details
                           in notes
                           (tab)";
    let form = format!(
        "  Question 1/1 (1 unanswered)\n  Which target?\n\n{options}\n\n  tab to add notes\n  enter to submit answer\n  esc to interrupt"
    );
    let no_description = form
        .replace("    Use the", "")
        .replace("      selected", "")
        .replace("  version of\n                           the file.", "");
    for (text, names) in [
        (&form, ["server", "client"]),
        (&no_description, ["server", "client"]),
        (
            &form.replace("server", "サーバ").replace("client", "端末  "),
            ["サーバ", "端末"],
        ),
    ] {
        for at in [1, 2] {
            let text = match at {
                1 => text.clone(),
                _ => text.replace("  › 1.", "    1.").replace("    2.", "  › 2."),
            };
            let mut screen = VtScreen::new(24, 40, 0);
            screen.feed(text.replace('\n', "\r\n").as_bytes());
            let panel = vapor_vt::question::read_live_question(
                ProviderKind::Codex,
                &screen,
                &screen.visible_lines(),
            )
            .unwrap();
            let Control::Choices { labels, selected } = panel.control else {
                panic!("lost the choice at {at}");
            };
            assert_eq!(selected, at);
            assert_eq!(
                labels,
                [
                    format!("Keep the current version of the file on the {}", names[0]),
                    format!("Keep the current version of the file on the {}", names[1]),
                    "None of the above".to_owned(),
                ]
            );
            assert!(panel.original.contains("Optionally,"));
            assert!(panel.body.contains("add details"));
        }
    }
    // Spaces in an option are not, by themselves, a column delimiter.
    let literal = read(&TARGET.replace("Desktop", "Keep  both")).unwrap();
    assert!(matches!(literal.control, Control::Choices {labels,..} if labels[0] == "Keep  both"));
    // Equal choices cannot be distinguished even after reassembly.
    let same = read(&form.replace("client", "server")).unwrap();
    assert!(same.control == Control::Preview);
    assert!(same.original.contains("Which target?"));
    let menu =
        "Which target?\n\n› 1. Keep\n  2. Keep\n  3. Other\nenter submit ⌃] skip ⇧→ main prompt";
    assert!(read(menu).unwrap().control == Control::Preview);
}

// [queue.first] [queue.unsure] Only an intact menu with a client-drawn
// pointer can keep its named buttons beside a private write-in.
#[test]
fn a_live_write_in_does_not_reduce_a_complete_menu_to_navigation() {
    use vapor_vt::question::read_live_question;
    let text = "  1 of 3\r\n  Which size?\r\n\r\n    1. Small\r\n    2. Large\r\n  \x1b[1m› 3. \x1b[mprivate\r\n       continuation\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt   ⇧← next question";
    for split in 0..=text.len() {
        let mut screen = VtScreen::new(24, 80, 0);
        let (first, rest) = text.as_bytes().split_at(split);
        screen.feed(first);
        screen.feed(rest);
        let q = read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines()).unwrap();
        assert!(q.drawn_choice);
        assert!(
            matches!(&q.control, Control::Draft { labels, selected: 3, .. } if labels == &["Small", "Large"])
        );
        for public in [&q.original, &q.body] {
            assert!(public.contains("Small") && public.contains("Large"));
            assert!(!public.contains("private") && !public.contains("continuation"));
        }
    }
}

// [queue.changed] Leaving the editor can shorten the last row. Only
// Codex's exact summary of the draft can accompany a named selection.
#[test]
fn a_named_choice_can_leave_a_draft_longer_than_its_label() {
    let menu = |selected, text: &str| {
        let (first, last) = if selected {
            ("    ", "  \x1b[1m›\x1b[m ")
        } else {
            ("  \x1b[1m›\x1b[m ", "    ")
        };
        let raw = format!(
            "  Size?\r\n\r\n{first}1. Small\r\n{last}2. {text}\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt"
        );
        let mut screen = VtScreen::new(24, 240, 0);
        screen.feed(raw.as_bytes());
        vapor_vt::question::read_live_question(
            ProviderKind::Codex,
            &screen,
            &screen.visible_lines(),
        )
        .unwrap()
    };
    let prefix = format!("{}e\u{301}", "a".repeat(124));
    let long = menu(true, &format!("{prefix}longer"));
    let summary = menu(false, &format!("{prefix}..."));
    assert!(summary.same_write_in(&long));
    assert!(!long.same_write_in(&summary));
    assert!(summary.write_in().is_none());
    assert!(!summary.same_write_in(&menu(true, &format!("{prefix}abc"))));
    assert!(!menu(false, &format!("{prefix}..")).same_write_in(&long));
    assert!(!menu(false, &format!("{}...", "a".repeat(125))).same_write_in(&long));
    let before = menu(true, &format!("a second line\r\n       {prefix}longer"));
    let shortened = format!("a second line\r\n       {}...", "a".repeat(111));
    assert!(menu(false, &shortened).same_write_in(&before));
}

// [queue.changed] A label that begins with a long word can start
// below its number when an arrow leaves the editor.
#[test]
fn a_named_answer_can_leave_a_path_that_wraps_inside_one_word() {
    let read = |editing, path: &str| {
        let (first, last) = if editing {
            ("    ", "  \x1b[1m›\x1b[m 2. ")
        } else {
            ("  \x1b[1m›\x1b[m ", "    2.\r\n       ")
        };
        let raw = format!(
            "  File?\r\n\r\n{first}1. Default\r\n{last}{path}\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt"
        );
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(raw.as_bytes());
        vapor_vt::question::read_live_question(
            ProviderKind::Codex,
            &screen,
            &screen.visible_lines(),
        )
        .unwrap()
    };
    let start = "a".repeat(71);
    for (end, label) in [
        ("path".to_owned(), "path".to_owned()),
        ("b".repeat(71), "b".repeat(54) + "..."),
    ] {
        let old = read(true, &format!("{start}\r\n       {end}"));
        let new = read(false, &format!("{start}\r\n       {label}"));
        assert!(
            matches!(&new.control, Control::Draft { labels, selected: 1, editable: false } if labels == &["Default"])
        );
        assert!(new.body == old.body && new.same_write_in(&old));
        assert!(new.write_in().is_none() && !new.original.contains(&start));
        let changed = read(false, &format!("{start}\r\n       x{label}"));
        assert!(!changed.same_write_in(&old));
    }
}

// [queue.changed] Codex can break an unspaced path, a question,
// or an option at a column boundary. Only a wrap may hide a space.
#[test]
fn expanding_a_draft_tolerates_a_line_break_inside_a_word() {
    let menu = |prompt: &str, name: &str, text: &str| {
        let raw = format!(
            "  {prompt}\r\n\r\n    1. {name}\r\n  \x1b[1m›\x1b[m 2. {text}\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt"
        );
        let mut screen = VtScreen::new(24, 200, 0);
        screen.feed(raw.as_bytes());
        screen.feed(format!("\x1b[4;{}H", 8 + text.len()).as_bytes());
        vapor_vt::question::read_live_question(
            ProviderKind::Codex,
            &screen,
            &screen.visible_lines(),
        )
        .unwrap()
    };
    let word = "ab".repeat(30);
    let split = format!("{}\r\n       {}", &word[..31], &word[31..]);
    let wide = menu("Which file?", "Default", &word);
    for narrow in [
        menu("Which file?", "Default", &split),
        menu("Which fi\r\n  le?", "Defa\r\n       ult", &split),
    ] {
        assert!(wide.expands_write_in(&narrow));
        assert!(!menu("Whichfile?", "Default", &word).expands_write_in(&narrow));
        assert!(!menu("Which file?", "De fault", &word).expands_write_in(&narrow));
        assert!(
            !menu("Which file?", "Default", &word.replacen("ab", "a b", 1))
                .expands_write_in(&narrow)
        );
    }
}

// [queue.unsure] A saved label, a clipped line, and a paste marker
// cannot supply the contents of a text field.
#[test]
fn only_an_active_unclipped_editor_can_supply_a_write_in() {
    use vapor_vt::question::read_live_question;
    let menu = "  Which size?\r\n\r\n    1. Small\r\n    2. Large\r\n  \x1b[1m› 3. \x1b[mNorth\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt";
    let active = |s: &str, col| {
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(format!("{s}\x1b[5;{col}H").as_bytes());
        read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines())
    };
    let offered = active(menu, 13).unwrap();
    assert_eq!(offered.write_in(), Some("North"));
    assert!(!offered.original.contains("North") && !offered.body.contains("North"));
    let cleared = |s: &str, col| {
        let mut screen = VtScreen::new(24, 80, 0);
        screen.feed(format!("{s}\x1b[5;{col}H").as_bytes());
        let lines = screen.visible_lines();
        read_live_question(ProviderKind::Codex, &screen, &lines)
            .is_some_and(|next| offered.cleared_write_in(&next, &screen, &lines))
    };
    let empty = menu.replace("North", "\x1b[2mOther\x1b[m");
    assert!(cleared(&empty, 8));
    assert!(!cleared(&empty, 9));
    assert!(!cleared(&empty.replace("size", "shape"), 8));
    assert!(!cleared(&empty.replace("Small", "Medium"), 8));
    assert!(!cleared(&menu.replace("North", "Other"), 8));
    for (changed, col) in [
        (menu.to_owned(), 12),
        (menu.replace("North", "North…"), 14),
        (menu.replace("North", "[Pasted Content 2000 chars]"), 35),
        (menu.replace("North", "North\r\n       line"), 13),
        (menu.replace("North", "Other"), 13),
        (menu.replace("    2. Large", "    3. Large"), 13),
        (menu.replace("enter", "f8"), 13),
    ] {
        assert!(active(&changed, col).is_none_or(|q| q.write_in().is_none()));
    }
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
    // [queue.changed] A change to the private row invalidates an arrow
    // regardless of which packet holds the pointer or the last letter.
    #[test]
    fn moving_the_pointer_does_not_change_a_live_draft(
        value in "[a-z]{1,48}", split in 0usize..200,
    ) {
        let parse = |pointed: bool, answer: &str| {
            let (first, last) = if pointed { ("    ", "  \x1b[1m›\x1b[m ") }
                else { ("  \x1b[1m›\x1b[m ", "    ") };
            let raw = format!("  Size?\r\n\r\n{first}1. Small\r\n{last}2. private-{answer}\r\n\r\n  \x1b[1menter\x1b[m submit   ⌃] skip   ⇧→ main prompt");
            let (left, right) = raw.as_bytes().split_at(split.min(raw.len()));
            let mut screen = VtScreen::new(24, 80, 0);
            screen.feed(left);
            screen.feed(right);
            vapor_vt::question::read_live_question(ProviderKind::Codex, &screen, &screen.visible_lines()).unwrap()
        };
        let before = parse(true, &value);
        let moved = parse(false, &value);
        let changed = parse(false, &format!("{value}z"));
        proptest::prop_assert!(before.same_write_in(&moved));
        proptest::prop_assert!(!before.same_write_in(&changed));
        for panel in [before, moved, changed] {
            proptest::prop_assert!(!panel.original.contains("private-") && !panel.body.contains("private-"));
            let named_only = matches!(&panel.control, Control::Draft{ labels, .. } if labels == &["Small"]);
            proptest::prop_assert!(named_only);
        }
    }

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
