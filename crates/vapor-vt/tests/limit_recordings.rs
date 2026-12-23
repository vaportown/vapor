// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Antigravity CLI 1.6.3 and Claude Code 2.1.357 against a stand-in service with made-up names.

use vapor_vt::{
    AntigravityState, ClaudeCodeState, ClaudeLimitNotice, FolderStep, LimitedModel, PromptEcho,
    ProviderKind, VtScreen, antigravity_limit_id, antigravity_limit_started, classify_antigravity,
    classify_claude_code, claude_limit_in_history, claude_limited_model,
    has_empty_working_composer, offers_paid_usage, prompt_echo, prompt_echo_while_working,
    read_claude_limit_menu, samples, shows_draft,
};

fn replay(bytes: &[u8]) -> VtScreen {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(bytes);
    screen
}

#[test]
fn a_long_title_in_the_rule_hides_neither_the_prompt_nor_the_limit() {
    let wide = include_bytes!("fixtures/limits/claude-copied-wide.raw");
    let narrow = include_bytes!("fixtures/limits/claude-copied-narrow.raw");
    let cut = include_bytes!("fixtures/limits/claude-copied-cut.raw");
    for (bytes, rows, cols, at) in [
        (&wide[..], 40, 120, 6_466),
        (&narrow[..], 24, 80, 6_338),
        (&cut[..], 24, 80, 6_086),
    ] {
        let mut screen = VtScreen::new(rows, cols, 0);
        screen.feed(&bytes[..at]);
        assert_eq!(
            classify_claude_code(&screen),
            ClaudeCodeState::EmptyInputBox,
            "byte {at}"
        );
        screen.feed(&bytes[at..]);
        assert_eq!(
            classify_claude_code(&screen),
            ClaudeCodeState::ClientResetWait,
            "byte {}",
            bytes.len()
        );
    }
}

#[test]
fn a_title_spans_the_editor_in_terminal_columns() {
    let provider = ProviderKind::ClaudeCode;
    for cols in [40, 80, 120, 220] {
        let rule = "─".repeat(cols);
        // Each fragment occupies five columns, even when it uses fewer characters.
        for fragment in ["a ─ b", "a ❯ b", "東京1"] {
            let title = format!(" {fragment}{} ─", "x".repeat(cols - 8));
            let mut screen = VtScreen::new(12, cols, 0);
            screen.feed(format!("{title}\r\n❯ \r\n{rule}\r\n  ? for shortcuts").as_bytes());
            assert_eq!(
                classify_claude_code(&screen),
                ClaudeCodeState::EmptyInputBox,
                "{title}"
            );
            screen.feed(b"\x1b[2;3HContinue");
            assert!(shows_draft(provider, &screen), "{title}");
            assert_eq!(
                prompt_echo(provider, &screen, "Continue"),
                Some(PromptEcho::Complete)
            );
        }
    }
}

#[test]
fn claude_quotes_in_answers_and_tool_output_are_not_refusals() {
    let idle = |history: &str| replay(samples::CLAUDE_IDLE.replace("⏺ Done.", history).as_bytes());
    let notice = "  ⎿  You've hit your Opus limit · resets 10pm";
    for history in [
        "❯ You've hit your Opus limit · resets 10pm",
        "⏺ You've hit your Opus limit · resets 10pm",
        "⏺ Now using usage credits",
        "⏺ Now using credits",
        "⏺ Usage limit reached · brief included wrap-up, then usage credits",
        "⏺ Bash(cat notice.txt)\r\n  ⎿  You've hit your usage limit",
        "⏺ Bash(cat notice.txt)\r\n  ⎿  Now using usage credits",
        "⏺ Bash(cat notice.txt)\r\n  ⎿  Now using credits",
        // The person's own command, typed after "!".
        "! cat notice.txt\r\n  ⎿  You've hit your usage limit",
        &format!("! printf '%s' \"$(cat notice.txt)\" |\r\n  head -1\r\n{notice}"),
        &format!("⏺ The client printed this line.\r\n\r\n{notice}"),
        &format!("⏺ Bash(cat notice.txt)\r\n{notice}"),
        &format!("● Read(a long file name\r\n     on two rows)\r\n{notice}"),
    ] {
        let screen = idle(history);
        assert_eq!(
            classify_claude_code(&screen),
            ClaudeCodeState::EmptyInputBox,
            "{history}"
        );
        assert!(screen.claude_limit_notice().is_none());
        assert!(!claude_limit_in_history(&screen.visible_lines()));
    }
    // The same row can be a real refusal on the request after a tool returned.
    let live = idle(&format!(
        "⏺ Bash(cat notice.txt)\r\n  ⎿  All clear\r\n{notice}"
    ));
    assert_eq!(
        classify_claude_code(&live),
        ClaudeCodeState::ClientResetWait
    );
    assert!(claude_limit_in_history(&live.visible_lines()));
    for before in [
        "⏺ Earlier answer.\r\n\r\n❯ Go on.",
        "! cat notice.txt\r\n  ⎿  All clear",
        "! cat notice.txt\r\n  ⎿  All clear\r\n\r\n❯ Go on.",
    ] {
        let next = idle(&format!("{before}\r\n{notice}"));
        assert_eq!(
            classify_claude_code(&next),
            ClaudeCodeState::ClientResetWait,
            "{before}"
        );
    }
}

#[test]
fn a_resumed_conversation_can_show_a_limit_that_already_ended() {
    let vapor = include_bytes!("fixtures/limits/claude-resumed-vapor.raw");
    let bare = include_bytes!("fixtures/limits/claude-resumed-bare.raw");
    for bytes in [&vapor[..4_561], &vapor[..10_407], &bare[..3_817]] {
        let screen = replay(bytes);
        assert_eq!(
            classify_claude_code(&screen),
            ClaudeCodeState::EmptyInputBox
        );
        assert!(screen.claude_limit_notice().is_none());
        assert_eq!(claude_limited_model(&screen), None);
    }
}

#[test]
fn an_antigravity_quote_cannot_supply_a_refusal_even_with_an_error_id() {
    let notice = "⚠ You have exhausted your quota on this model.";
    let id = "Error ID: 11111111-2222-4333-8444-555555555555-1234";
    let editor = samples::ANTIGRAVITY_IDLE.trim_start_matches("\x1b[2J\x1b[H");
    for prefix in ["● ", "  ", "  ⎿  ", "> "] {
        let frame = format!("{prefix}{notice}\r\n{id}\r\n\r\n{editor}");
        let screen = replay(frame.as_bytes());
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::EmptyInputBox
        );
        assert!(screen.antigravity_limit().is_none());
        assert!(antigravity_limit_id(&screen).is_none());
    }
    let live = replay(format!("{notice}\r\n{id}\r\n\r\n{editor}").as_bytes());
    assert!(live.antigravity_limit().unwrap().model_only());
}

#[test]
fn a_limit_on_one_model_names_the_model() {
    let weekly = include_bytes!("fixtures/limits/claude-week-claimed.raw");
    for (bytes, model) in [
        (
            &include_bytes!("fixtures/limits/claude-opus-limit.raw")[..],
            Some("Opus"),
        ),
        (
            &include_bytes!("fixtures/limits/claude-opus-limit-fallback-flag.raw")[..],
            Some("Opus"),
        ),
        (&weekly[..5_689], None),
    ] {
        let (partial, end) = bytes.split_at(bytes.len() - b"\x1b[?2026l".len());
        let mut screen = replay(partial);
        assert_eq!(claude_limited_model(&screen), None);
        screen.feed(end);
        assert_eq!(classify_claude_code(&screen), ClaudeCodeState::LimitDialog);
        assert_eq!(
            read_claude_limit_menu(&screen).unwrap().step_to_wait(),
            FolderStep::MoveDown
        );
        assert!(offers_paid_usage(&screen));
        assert!(screen.claude_limit_notice().is_none());
        assert_eq!(
            claude_limited_model(&screen),
            model.map(|name| LimitedModel::Named(name.into()))
        );
    }
    for (at, state) in [
        (7_404, ClaudeCodeState::ClientResetWait),
        (8_649, ClaudeCodeState::EmptyInputBox),
    ] {
        let screen = replay(&weekly[..at]);
        assert_eq!(classify_claude_code(&screen), state);
        assert_eq!(claude_limited_model(&screen), None);
    }
}

#[test]
fn a_reset_wait_ends_without_spending_credits() {
    use ClaudeCodeState::{ClientResetWait, EmptyInputBox, LimitDialog};
    let auto = include_bytes!("fixtures/limits/claude-week-auto.raw");
    let again = include_bytes!("fixtures/limits/claude-week-again.raw");
    let agents = include_bytes!("fixtures/limits/claude-helpers-agents.raw");
    let workflow = include_bytes!("fixtures/limits/claude-helpers-workflow.raw");
    for (bytes, at, state) in [
        (&auto[..], 4_760, ClientResetWait),
        (auto, 5_950, EmptyInputBox),
        (again, 6_194, ClientResetWait),
        (again, 7_912, ClientResetWait),
        (again, 13_767, LimitDialog),
        (agents, 6_959, EmptyInputBox),
        (agents, 9_302, LimitDialog),
        (agents, 17_869, ClientResetWait),
        (agents, 23_135, EmptyInputBox),
        (workflow, 5_612, EmptyInputBox),
        (workflow, 7_352, LimitDialog),
        (workflow, 9_218, ClientResetWait),
        (workflow, 10_455, EmptyInputBox),
    ] {
        let screen = replay(&bytes[..at]);
        assert_eq!(classify_claude_code(&screen), state, "byte {at}");
        assert_eq!(
            offers_paid_usage(&screen),
            state == LimitDialog,
            "byte {at}"
        );
        assert_eq!(
            screen
                .claude_limit_notice()
                .map(|notice| notice.using_credits()),
            (state == ClientResetWait).then_some(false),
            "byte {at}"
        );
    }
}

#[test]
fn claude_can_spend_credits_while_still_working() {
    let provider = ProviderKind::ClaudeCode;
    // Synthetic status rows. The recordings above only show offers to switch.
    for notice in [
        "Now using usage credits",
        "⚠ You're now using usage credits · Your 5-hour limit resets 10pm",
        "You’re now using extra usage · Your weekly limit resets Wed 8pm",
        "Now using extra usage",
        "Now using credits",
        "Continuing with usage credits",
        "⚠ Usage limit reached · brief included wrap-up, then usage credits",
    ] {
        let frame = format!(
            "\x1b[?2026h──────────────\r\n❯ \r\n──────────────\r\n  {notice}\r\n  esc to interrupt"
        );
        let mut screen = replay(frame.as_bytes());
        assert!(screen.claude_limit_notice().is_none());
        screen.feed(b"\x1b[?2026l");
        assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Working);
        assert!(!has_empty_working_composer(provider, &screen));
        assert!(!offers_paid_usage(&screen));
        assert!(
            screen.claude_limit_notice().unwrap().using_credits(),
            "{notice}"
        );
        screen.feed(b"\r\x1b[2K");
        assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Unknown);
        assert_eq!(
            screen.claude_limit_notice(),
            Some(ClaudeLimitNotice::UsageCredits)
        );
        screen.feed(b"\x1b[4;1H\x1b[2K");
        assert_eq!(screen.claude_limit_notice(), None);
        assert_eq!(
            classify_claude_code(&screen),
            ClaudeCodeState::EmptyInputBox
        );
    }
    let mut paid = replay(
        "  ⎿  You've hit your weekly limit · resets 10pm\r\n──────────────\r\n❯ \r\n──────────────\r\n  Now using usage credits".as_bytes(),
    );
    assert_eq!(classify_claude_code(&paid), ClaudeCodeState::Unknown);
    assert!(paid.claude_limit_notice().unwrap().using_credits());
    assert!(!claude_limit_in_history(&paid.visible_lines()));
    paid.feed(b"\x1b[3;3Hkeep this");
    assert!(shows_draft(provider, &paid));
    assert_eq!(
        paid.claude_limit_notice(),
        Some(ClaudeLimitNotice::UsageCredits)
    );
    assert_eq!(prompt_echo(provider, &paid, "keep this"), None);
    assert_eq!(
        prompt_echo_while_working(provider, &paid, "keep this"),
        None
    );
}

/// The last rows of a turn that goes on with credits, as Claude Code 2.1.357 drew them at
/// a weekly limit: at first, ten seconds later, and after Escape.
#[test]
fn claude_says_above_the_editor_that_it_pays() {
    let long = "You're now using usage credits · Your weekly limit resets Dec 29 at 3:43am (UTC)";
    for (cols, notice, says) in [
        (120, long, true),
        (120, "Now using usage credits", true),
        (
            60,
            "You're now using usage credits · Your weekly limit rese…",
            true,
        ),
        (28, "You're now using usage c…", true),
        (120, "Now using usage credits · draft stashed", true),
        (
            60,
            "You're now using usage credits · Your w… · draft stashed",
            true,
        ),
        (60, "◐ medium · /effort", false),
        (60, "◐ medium · /effort · draft stashed", false),
        (20, "draft stashed", false),
        (
            60,
            "You're now using a borrowed laptop · Your mail wai…",
            false,
        ),
        (18, "You're now usin…", false),
    ] {
        let rule = "─".repeat(cols);
        let status = |working| {
            if working {
                "esc to interrupt"
            } else {
                "? for shortcuts"
            }
        };
        let screen = |above: &str, working: bool| {
            let turn = if working {
                "⏺ One step\r\n  ⎿  $ sleep 4; echo step\r\n✽ Marinating… (8s · ↓ 20 tokens)"
            } else {
                "  Ran 5 shell commands\r\n  ⎿  Interrupted · What should Claude do instead?"
            };
            let mut screen = VtScreen::new(14, cols, 0);
            screen.feed(
                format!(
                    "{turn}\r\n{above}\r\n{rule}\r\n❯ \r\n{rule}\r\n  {}",
                    status(working)
                )
                .as_bytes(),
            );
            screen
        };
        let ending = |before: usize| format!("{notice:>0$}", cols - before);
        let above = ending(2);
        let pays = |screen: &VtScreen| {
            screen
                .claude_limit_notice()
                .is_some_and(ClaudeLimitNotice::using_credits)
        };
        let works = screen(&above, true);
        assert_eq!(pays(&works), says, "{cols} {notice}");
        assert!(!works.claude_rests_on_credits(), "{cols} {notice}");
        let rests = screen(&above, false);
        assert_eq!(pays(&rests), says, "{cols} {notice}");
        assert_eq!(rests.claude_rests_on_credits(), says, "{cols} {notice}");
        let aside = notice.ends_with("draft stashed");
        assert_eq!(rests.claude_draft_put_aside(), Some(aside), "{notice}");
        // The same words elsewhere in that row are the conversation's.
        for elsewhere in [ending(4), format!("{} So.", ending(8))] {
            let quotes = screen(&elsewhere, true);
            assert!(!pays(&quotes), "{cols} {elsewhere}");
            assert_eq!(quotes.claude_draft_put_aside(), Some(false), "{elsewhere}");
        }
    }
}

/// In its classic renderer Claude Code 2.1.357 says it below the editor: at the right end of its
/// row of modes and keys, or under that row in a terminal without room for both.
#[test]
fn claude_says_below_the_editor_that_it_pays_in_its_classic_renderer() {
    const SAYS: &str = "Now using usage credits";
    const MODE: &str = "  ⏵⏵ auto mode on (shift+tab to cycle)";
    let long = "You're now using usage credits · Your weekly limit resets Dec 24 at 10:44pm (UTC)";
    let cut = "You're now using usage credits · Your weekly limit resets Dec 24 at 10:47pm…";
    let until = |left: &str, right: &str, column: usize| {
        format!("{left}{right:>0$}", column - left.chars().count())
    };
    let screen = |cols: usize, turn: &str, draft: &str, below: &[String]| {
        let (rule, below) = ("─".repeat(cols), below.join("\r\n"));
        let mut screen = VtScreen::new(18, cols, 0);
        screen.feed(format!("{turn}\r\n\r\n{rule}\r\n❯ {draft}\r\n{rule}\r\n{below}").as_bytes());
        screen
    };
    let pays = |screen: &VtScreen| {
        let notice = screen.claude_limit_notice();
        notice.is_some_and(ClaudeLimitNotice::using_credits)
    };
    let turn = "⏺ Bash(sleep 7; echo step)\r\n✶ Architecting… (3s · ↓ 15 tokens)";
    let done = "⏺ The work is finished.";
    let works = format!("{MODE} · esc to interrupt");
    for (cols, working, resting) in [
        (
            156,
            vec![until(&works, SAYS, 154), until("", long, 154)],
            vec![until(MODE, SAYS, 154)],
        ),
        (
            80,
            vec![works.clone(), until("", SAYS, 78), until("", cut, 78)],
            vec![until(MODE, SAYS, 78)],
        ),
        // One column lies between the two.
        (
            83,
            vec![until(&works, SAYS, 81)],
            vec![until(MODE, SAYS, 81)],
        ),
        // The person's own status line stands above the modes.
        (
            60,
            vec!["  main".to_owned(), works.clone(), until("", SAYS, 58)],
            vec!["  main".to_owned(), MODE.to_owned(), until("", SAYS, 58)],
        ),
    ] {
        let working = screen(cols, turn, "", &working);
        assert!(pays(&working), "{cols}");
        assert_eq!(classify_claude_code(&working), ClaudeCodeState::Working);
        assert!(!working.claude_rests_on_credits(), "{cols}");
        let resting = screen(cols, done, "", &resting);
        assert!(resting.claude_rests_on_credits(), "{cols}");
    }

    // It says last, in the last row, that the person put a draft aside.
    let reads = |turn: &str, draft: &str, below: &[String]| {
        let screen = screen(156, turn, draft, below);
        (pays(&screen), screen.claude_draft_put_aside())
    };
    let effort = [until(MODE, "◐ medium · /effort · draft stashed", 154)];
    assert_eq!(reads(done, "", &effort), (false, Some(true)));
    // The next prompt is typed.
    assert_eq!(reads(done, "Go on", &effort), (false, Some(true)));
    let alone = [until(MODE, "draft stashed", 154)];
    assert_eq!(reads(done, "", &alone), (false, Some(true)));
    let one = [until(
        &works,
        "Now using usage credits · draft stashed",
        154,
    )];
    assert_eq!(reads(turn, "", &one), (true, Some(true)));
    let two = [
        until(&works, SAYS, 138),
        until("", "draft restored · draft stashed", 154),
    ];
    assert_eq!(reads(turn, "", &two), (true, Some(true)));
    // It is back in the editor.
    let back = [until(&works, "draft restored", 154)];
    assert_eq!(reads(turn, "Go on", &back), (false, None));
    let quoted = format!("⏺ Read(notes.txt)\r\n{}", until("", "draft stashed", 154));
    let modes = [works.clone()];
    assert_eq!(reads(&quoted, "", &modes), (false, Some(false)));

    // Everywhere else the same words are somebody's text: in a file that the agent shows, also one
    // with the picture of such a client, in a draft, and in the person's own status line.
    let row = until(&works, SAYS, 154);
    let rule = "─".repeat(156);
    let picture = format!("  ⎿  \r\n{rule}\r\n❯ \r\n{rule}\r\n{row}");
    let client = [works.clone()];
    for (turn, draft, below) in [
        (format!("⏺ {SAYS}\r\n{turn}"), "", &client[..]),
        (format!("⏺ Read(notes.txt)\r\n{row}"), "", &client),
        (format!("⏺ Read(notes.txt)\r\n{picture}"), "", &client),
        (turn.to_owned(), SAYS, &client),
        (turn.to_owned(), &until("", SAYS, 152), &client),
        (
            turn.to_owned(),
            "",
            &[works.clone(), format!("  main · {SAYS}")],
        ),
        (turn.to_owned(), "", &[until(&works, SAYS, 150)]),
        (
            turn.to_owned(),
            "",
            &[until(&works, "Now using usage credits?", 154)],
        ),
    ] {
        let screen = screen(156, &turn, draft, below);
        assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Working);
        assert!(!pays(&screen), "{turn} | {draft} | {below:?}");
    }
}

/// Ctrl+S puts a draft aside. The next prompt brings it back into the editor, and the menu of a
/// limit can hide it there.
#[test]
fn claude_says_that_a_draft_is_put_aside() {
    let menu = include_bytes!("fixtures/limits/claude-put-aside.raw");
    let turn = include_bytes!("fixtures/limits/claude-put-aside-in-a-turn.raw");
    let none = include_bytes!("fixtures/limits/claude-week-claimed.raw");
    for (bytes, at, says) in [
        (&menu[..], 3_329, None),
        (&menu[..], 3_498, Some(true)),
        // The next prompt is typed.
        (&menu[..], 3_601, Some(true)),
        // The draft is back, and then the menu comes.
        (&menu[..], 4_086, None),
        (&menu[..], 5_040, None),
        (&turn[..], 5_500, Some(true)),
        (&turn[..], 9_107, Some(true)),
        (&none[..], 7_404, Some(false)),
    ] {
        let screen = replay(&bytes[..at]);
        assert_eq!(screen.claude_draft_put_aside(), says, "byte {at}");
    }
}

#[test]
fn claude_paid_wrap_up_must_finish_drawing_across_rows() {
    for cols in [40, 60, 80] {
        let mut screen = VtScreen::new(12, cols, 0);
        let rule = "─".repeat(cols);
        screen.feed(format!(
            "{rule}\r\n❯ \r\n{rule}\r\n  ⚠ Usage limit reached · brief included wrap-up, then usage cred"
        ).as_bytes());
        assert_eq!(screen.claude_limit_notice(), None, "{cols}");
        screen.feed(b"its\r\n  esc to interrupt");
        assert_eq!(classify_claude_code(&screen), ClaudeCodeState::Working);
        assert_eq!(
            screen.claude_limit_notice(),
            Some(ClaudeLimitNotice::UsageCredits),
            "{cols}"
        );
    }
}

#[test]
fn antigravitys_refusals_for_claude_and_gpt_models_are_limits_too() {
    for bytes in [
        &include_bytes!("fixtures/limits/agy-third-party-week.raw")[..],
        &include_bytes!("fixtures/limits/agy-third-party-five.raw")[..],
    ] {
        // The editor is visible before the client finishes the synchronized update.
        let (partial, end) = bytes.split_at(bytes.len() - b"\x1b[?2026l".len());
        let mut screen = replay(partial);
        assert!(antigravity_limit_started(&screen, None));
        assert!(screen.antigravity_limit().is_none());
        assert!(antigravity_limit_id(&screen).is_none());
        screen.feed(end);
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::UsageLimitRefusal
        );
        let id = antigravity_limit_id(&screen).unwrap();
        assert!(!antigravity_limit_started(&screen, Some(&id)));
        let limit = screen.antigravity_limit().unwrap();
        assert!(limit.third_party_only());
        assert!(!limit.model_only());
        assert_eq!(limit.reset_after_secs, Some(4_323));
    }
}

#[test]
fn antigravitys_own_words_for_a_refusal_are_a_limit_too() {
    let quota = include_bytes!("fixtures/limits/agy-quota.raw");
    let typed = include_bytes!("fixtures/limits/agy-quota-typed.raw");
    let pro = include_bytes!("fixtures/limits/agy-quota-pro.raw");
    let ultra = include_bytes!("fixtures/limits/agy-quota-ultra.raw");
    let idle = replay(&quota[..6_474]);
    assert_eq!(classify_antigravity(&idle), AntigravityState::EmptyInputBox);
    assert!(idle.antigravity_limit().is_none());
    for (bytes, at, model_only, seconds) in [
        (&quota[..], 10_068, true, Some(44)),
        (&typed[..], 10_039, true, None),
        (&pro[..], 10_089, false, Some(40)),
        (&ultra[..], 10_264, false, Some(40)),
    ] {
        let mut screen = replay(&bytes[..at]);
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::UsageLimitRefusal
        );
        assert!(antigravity_limit_id(&screen).is_some());
        let limit = screen.antigravity_limit().unwrap();
        assert!(!limit.third_party_only());
        assert_eq!(limit.model_only(), model_only);
        assert_eq!(limit.reset_after_secs, seconds);

        screen.feed(&bytes[at..]);
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::EmptyInputBox
        );
        assert!(screen.antigravity_limit().is_none());
    }
}

/// An account without auto mode shows its model alone, and the keys leave the last row with
/// the first letter.
#[test]
fn antigravity_is_read_without_a_mode_beside_its_model() {
    let agy = ProviderKind::Antigravity;
    let claude = include_bytes!("fixtures/limits/agy-claude-model.raw");
    let quota = include_bytes!("fixtures/limits/agy-quota.raw");
    let typed = include_bytes!("fixtures/limits/agy-quota-typed.raw");
    let pro = include_bytes!("fixtures/limits/agy-quota-pro.raw");
    for (bytes, at) in [(&claude[..], 4_817), (&quota[..], 4_808)] {
        assert_eq!(
            classify_antigravity(&replay(&bytes[..at])),
            AntigravityState::WorkspaceTrustDialog,
            "byte {at}"
        );
    }
    let sentence = "Continue where you left off.";
    for (bytes, at, text) in [
        (&claude[..], 6_574, "Do the small task."),
        (&quota[..], 10_157, sentence),
        (&typed[..], 10_128, sentence),
        (&pro[..], 10_178, sentence),
    ] {
        let screen = replay(&bytes[..at]);
        assert!(shows_draft(agy, &screen), "byte {at}");
        assert_eq!(
            prompt_echo(agy, &screen, text),
            Some(PromptEcho::Complete),
            "byte {at}"
        );
    }
}

/// With every usage indicator on, the rule under the editor says how full the context is, and
/// the quota follows the model.
#[test]
fn antigravitys_usage_indicators_do_not_hide_its_editor() {
    let bytes = include_bytes!("fixtures/limits/agy-indicators.raw");
    for (at, state) in [
        (6_568, AntigravityState::EmptyInputBox),
        (7_640, AntigravityState::Working),
        (8_239, AntigravityState::EmptyInputBox),
    ] {
        assert_eq!(
            classify_antigravity(&replay(&bytes[..at])),
            state,
            "byte {at}"
        );
    }
    for at in [8_318, 8_381] {
        assert_eq!(
            prompt_echo(
                ProviderKind::Antigravity,
                &replay(&bytes[..at]),
                "Do the small task."
            ),
            Some(PromptEcho::Complete),
            "byte {at}"
        );
    }
}

/// With a message in its queue the client's last row names no key that stops the turn.
#[test]
fn antigravity_works_while_a_message_waits_in_its_queue() {
    let agy = ProviderKind::Antigravity;
    let bytes = include_bytes!("fixtures/limits/agy-queued.raw");
    for (at, empty) in [(9_328, false), (10_370, true), (10_739, false)] {
        let screen = replay(&bytes[..at]);
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::Working,
            "byte {at}"
        );
        assert_eq!(has_empty_working_composer(agy, &screen), empty, "byte {at}");
    }
    assert_eq!(
        prompt_echo_while_working(agy, &replay(bytes), "My draft."),
        Some(PromptEcho::Complete)
    );
}
