// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use proptest::prelude::*;
use vapor_vt::{
    AntigravityState, ClaudeCodeState, ProgramStatus, ProviderKind, ScreenClassification, VtScreen,
    classify, encode_osc_7501, read_folder_question, read_folder_question_lines,
};

fn vt_token_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // Arbitrary raw bytes (including invalid UTF-8 and random controls)
        prop::collection::vec(any::<u8>(), 1..=8),
        // Printable ASCII
        "[ -~]{1,12}".prop_map(String::into_bytes),
        // Multi-byte UTF-8 including box/prompt/curly apostrophe/CJK/emoji
        prop::sample::select(vec![
            "■ You’ve hit your usage limit".as_bytes().to_vec(),
            "❯ ".as_bytes().to_vec(),
            "› ".as_bytes().to_vec(),
            "│ ❯ │".as_bytes().to_vec(),
            "✽ Thinking…".as_bytes().to_vec(),
            "⠋ Working…".as_bytes().to_vec(),
            "日本語テスト".as_bytes().to_vec(),
            "🚀✨🔥".as_bytes().to_vec(),
            // Rows of the dialogs and composers the screen readers look for.
            "────────────────────".as_bytes().to_vec(),
            " Accessing workspace:".as_bytes().to_vec(),
            " ❯ No, exit".as_bytes().to_vec(),
            "   Yes, I trust this folder".as_bytes().to_vec(),
            " Enter to confirm · Esc to cancel".as_bytes().to_vec(),
            "  Folder access".as_bytes().to_vec(),
            "› 1. Trust and continue".as_bytes().to_vec(),
            "  enter continue · esc back".as_bytes().to_vec(),
            "> Yes, I trust this folder".as_bytes().to_vec(),
            "  ↑/↓ Navigate · enter Confirm".as_bytes().to_vec(),
            "  GPT-6.2-Astra high · ~".as_bytes().to_vec(),
            "? for shortcuts".as_bytes().to_vec(),
            "  ⚠ Usage limit reached · limit resets 10pm"
                .as_bytes()
                .to_vec(),
        ]),
        // Control bytes
        prop::sample::select(vec![
            b"\r".to_vec(),
            b"\n".to_vec(),
            b"\r\n".to_vec(),
            b"\x08".to_vec(),
            b"\t".to_vec(),
            b"\x1b".to_vec(),
            b"\x1b(B".to_vec(),
            b"\x1bM".to_vec(),
            // Synchronized output: a frame's start and end.
            b"\x1b[?2026h".to_vec(),
            b"\x1b[?2026l".to_vec(),
        ]),
        // CSI cursor moves, erases, SGR, private modes
        (
            prop::option::of(prop::sample::select(vec![b'?', b'>'])),
            prop::collection::vec(0u16..=300, 0..=4),
            prop::sample::select(vec![
                b'A', b'B', b'C', b'D', b'E', b'F', b'G', b'd', b'H', b'f', b'J', b'K', b'm', b'h',
                b'l', b'X', b'P', b'@', b'L', b'M', b'S', b'T', b'I', b'Z', b'`', b'b',
            ]),
        )
            .prop_map(|(prefix, params, final_byte)| {
                let mut out = vec![0x1B, b'['];
                if let Some(p) = prefix {
                    out.push(p);
                }
                for (idx, val) in params.iter().enumerate() {
                    if idx > 0 {
                        out.push(b';');
                    }
                    out.extend_from_slice(val.to_string().as_bytes());
                }
                out.push(final_byte);
                out
            }),
        // OSC sequences (BEL-terminated and ST-terminated)
        ("[ -~]{0,20}", any::<bool>()).prop_map(|(payload, use_st)| {
            let mut out = b"\x1b]7501;state=working:app=fuzz:msg=".to_vec();
            out.extend_from_slice(payload.as_bytes());
            if use_st {
                out.extend_from_slice(b"\x1b\\");
            } else {
                out.push(0x07);
            }
            out
        }),
    ]
}

fn vt_stream_strategy() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(vt_token_strategy(), 0..=40)
        .prop_map(|tokens| tokens.into_iter().flatten().collect())
}

fn feed_in_chunks(screen: &mut VtScreen, stream: &[u8], chunk_sizes: &[usize]) {
    let mut offset = 0;
    let mut chunk_idx = 0;
    while offset < stream.len() {
        let size = chunk_sizes[chunk_idx % chunk_sizes.len()].max(1);
        let end = (offset + size).min(stream.len());
        let prev_epoch = screen.screen_epoch;
        screen.feed(&stream[offset..end]);
        assert!(screen.screen_epoch >= prev_epoch);
        offset = end;
        chunk_idx += 1;
    }
}

fn assert_bounds(screen: &VtScreen, rows: usize, cols: usize, max_scrollback: usize) {
    assert_eq!(screen.rows(), rows);
    assert_eq!(screen.cols(), cols);
    assert_eq!(screen.grid().len(), rows);
    for row in screen.grid() {
        assert_eq!(row.len(), cols);
    }
    assert!(screen.scrollback_len() <= max_scrollback);
    let (r, c) = screen.cursor();
    assert!(r < rows);
    assert!(c < cols);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn codex_meter_never_supplies_a_refusal_or_hides_a_question(
        cols in 56usize..=130,
        remaining in 0u8..=100,
        detail in prop::bool::ANY,
        chunks in prop::collection::vec(1usize..=29, 1..=22),
        case in 0u8..=4,
    ) {
        let label = if detail { " · /status" } else { "" };
        let emphasis = if remaining <= 5 { "only " } else { "" };
        let meter = format!("⚠ weekly limit: {emphasis}{remaining}% left{label}");
        let after = match case {
            1 => "  ? 1 question\r\n",
            2 => "• Done.\r\n",
            _ => "",
        };
        let prompt = if case == 3 { "› Hold the release" } else { "› Ask Codex to do anything" };
        let notice = if case == 4 { "" } else { "■ You've hit your usage limit.\r\n" };
        let width = cols - 3;
        let frame = format!("{notice}{after}{meter:>width$}\r\n{prompt}\r\n\r\n  GPT-6.3-Astra persistent · ~\r\n  ← for agents · ? for shortcuts");
        let mut screen = VtScreen::new(15, cols, 0);
        feed_in_chunks(&mut screen, frame.as_bytes(), &chunks);
        prop_assert_eq!(
            vapor_vt::classify_codex(&screen) == vapor_vt::CodexState::UsageLimitRefusal,
            case == 0
        );
        prop_assert_eq!(
            vapor_vt::codex_editor(&screen.visible_lines()) == Some(vapor_vt::CodexEditor::EmptyAtLimit),
            case == 0
        );
    }

    #[test]
    fn gemini_model_comes_from_the_settled_footer_across_byte_splits(
        cols in 54usize..=142,
        chunks in prop::collection::vec(1usize..=29, 1..=21),
        other in prop::bool::ANY,
    ) {
        let mut frame = vapor_vt::samples::ANTIGRAVITY_USAGE_LIMIT.to_string();
        if other {
            frame = frame.replace("Gemini 4 Neon", "Claude Opus");
        }
        let mut screen = VtScreen::new(18, cols, 0);
        screen.feed(b"\x1b[?2026h");
        feed_in_chunks(&mut screen, frame.as_bytes(), &chunks);
        prop_assert!(vapor_vt::antigravity_gemini_editor(&screen).is_none());
        screen.feed(b"\x1b[?2026l");
        prop_assert_eq!(vapor_vt::antigravity_gemini_editor(&screen).is_some(), !other);
        let original = "11111111-2222-4333-8444-555555555555-1234";
        prop_assert!(!vapor_vt::antigravity_retry_interrupted(&screen, original));
        prop_assert!(vapor_vt::antigravity_retry_interrupted(&screen, "different"));
        feed_in_chunks(&mut screen, vapor_vt::samples::ANTIGRAVITY_COMMAND_APPROVAL.as_bytes(), &chunks);
        prop_assert!(vapor_vt::antigravity_retry_interrupted(&screen, original));
    }

    #[test]
    fn chunk_boundary_invariance_structured_vt_stream(
        rows in 1usize..=12,
        cols in 1usize..=40,
        max_scrollback in 0usize..=16,
        stream in vt_stream_strategy(),
        chunk_sizes in prop::collection::vec(1usize..=16, 1..=32),
    ) {
        let mut whole = VtScreen::new(rows, cols, max_scrollback);
        whole.feed(&stream);
        let mut single = VtScreen::new(rows, cols, max_scrollback);
        for &byte in &stream {
            single.feed_byte(byte);
        }
        prop_assert_eq!(&whole, &single);

        let mut chunked = VtScreen::new(rows, cols, max_scrollback);
        feed_in_chunks(&mut chunked, &stream, &chunk_sizes);

        assert_bounds(&whole, rows, cols, max_scrollback);
        assert_bounds(&chunked, rows, cols, max_scrollback);

        prop_assert_eq!(chunked.grid(), whole.grid());
        prop_assert_eq!(chunked.visible_lines(), whole.visible_lines());
        prop_assert_eq!(
            chunked.tail_text(rows + max_scrollback),
            whole.tail_text(rows + max_scrollback)
        );
        prop_assert_eq!(chunked.cursor(), whole.cursor());
        prop_assert_eq!(chunked.screen_epoch, whole.screen_epoch);
        prop_assert_eq!(chunked, whole);
    }

    #[test]
    fn person_questions_survive_arbitrary_byte_splits(
        chunk_sizes in prop::collection::vec(1usize..=31, 1..=24),
        codex in any::<bool>(),
    ) {
        use vapor_vt::{ClientDialog, ProviderKind, client_dialog_lines};
        let (provider, stream) = if codex {
            (ProviderKind::Codex, "\x1b[2J\x1b[H  Question 1/1 (1 unanswered)\r\n  Pick one.\r\n  › 1. First\r\n    2. Second\r\n  tab to add notes | enter to submit answer | esc to interrupt".as_bytes())
        } else {
            (ProviderKind::ClaudeCode, include_bytes!("fixtures/claude-ask-user-question-120x40.raw").as_slice())
        };
        let mut screen = VtScreen::new(40, 120, 4);
        feed_in_chunks(&mut screen, stream, &chunk_sizes);
        prop_assert_eq!(client_dialog_lines(provider, &screen.visible_lines()), Some(ClientDialog::Question));
        prop_assert!(vapor_vt::read_approval_request(provider, &screen).is_none());
    }

    // [terminal.safe]
    #[test]
    fn chunk_boundary_invariance_arbitrary_raw_bytes(
        rows in 1usize..=8,
        cols in 1usize..=16,
        max_scrollback in 0usize..=8,
        stream in prop::collection::vec(any::<u8>(), 0..=256),
        chunk_sizes in prop::collection::vec(1usize..=11, 1..=32),
    ) {
        let mut whole = VtScreen::new(rows, cols, max_scrollback);
        whole.feed(&stream);
        let mut single = VtScreen::new(rows, cols, max_scrollback);
        for &byte in &stream {
            single.feed_byte(byte);
        }
        prop_assert_eq!(&whole, &single);

        let mut chunked = VtScreen::new(rows, cols, max_scrollback);
        feed_in_chunks(&mut chunked, &stream, &chunk_sizes);

        assert_bounds(&whole, rows, cols, max_scrollback);
        assert_bounds(&chunked, rows, cols, max_scrollback);

        prop_assert_eq!(chunked.grid(), whole.grid());
        prop_assert_eq!(chunked.visible_lines(), whole.visible_lines());
        prop_assert_eq!(chunked, whole);
    }

    #[test]
    fn status_reports_and_controls_have_the_same_byte_boundaries(
        cols in 1usize..=44,
        stream in vt_stream_strategy(),
    ) {
        let mut batched = VtScreen::new(3, cols, 4);
        let mut single = batched.clone();
        let mut bytes = stream.as_slice();
        while !bytes.is_empty() {
            let before = bytes;
            let event = batched.feed_next(&mut bytes);
            let consumed = &before[..before.len() - bytes.len()];
            let (&last, run) = consumed.split_last().expect("parser must advance");
            if !run.is_empty() {
                prop_assert!(consumed.iter().all(|b| (0x20..=0x7e).contains(b)));
            }
            for &b in run {
                prop_assert_eq!(single.feed_byte_with_status(b), None);
            }
            prop_assert_eq!(single.feed_byte_with_status(last), event);
            prop_assert_eq!(&batched, &single);
        }
    }

    #[test]
    fn screen_readers_never_panic_and_agree_on_arbitrary_screens(
        rows in 1usize..=12,
        cols in 1usize..=40,
        stream in vt_stream_strategy(),
        resized in prop::option::of((1usize..=12, 1usize..=40)),
        tail in vt_stream_strategy(),
    ) {
        let mut screen = VtScreen::new(rows, cols, 4);
        screen.feed(&stream);
        if let Some((rows, cols)) = resized {
            screen.resize(rows, cols);
        }
        screen.feed(&tail);
        let lines = screen.visible_lines();
        for provider in [
            ProviderKind::ClaudeCode,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Grok,
        ] {
            let state = classify(provider, &screen);
            let question = read_folder_question(provider, &screen);
            let by_lines = read_folder_question_lines(provider, &lines, screen.cols());
            // The screen adds two conditions to what its rows read as, and nothing else.
            let settled = screen.frame_complete() && screen.drawn_since_resize();
            prop_assert_eq!(&question, &if settled { by_lines } else { None });
            if let Some(question) = &question {
                prop_assert!(question.selected < question.choice_count);
                prop_assert!(question.accept < question.choice_count);
                prop_assert_eq!(question.provider, provider);
            }
            // A dialog state and a read question are the same thing.
            match state {
                ScreenClassification::ClaudeCode(state) => prop_assert_eq!(
                    state == ClaudeCodeState::FolderTrustDialog,
                    question.is_some()
                ),
                ScreenClassification::Grok(_) => prop_assert!(question.is_none()),
                ScreenClassification::Antigravity(state) => prop_assert_eq!(
                    state == AntigravityState::WorkspaceTrustDialog,
                    question.is_some()
                ),
                ScreenClassification::Codex(state) => {
                    if settled && vapor_vt::codex_editor(&lines) == Some(vapor_vt::CodexEditor::EmptyAtLimit) {
                        prop_assert_eq!(state, vapor_vt::CodexState::UsageLimitRefusal);
                    }
                }
            }
        }
    }

    #[test]
    fn osc7501_sanitization_and_screen_invisibility(
        status_idx in 0usize..5,
        message in ".*",
        chunk_sizes in prop::collection::vec(1usize..=7, 1..=16),
    ) {
        let status = [
            ProgramStatus::Idle,
            ProgramStatus::Working,
            ProgramStatus::Blocked,
            ProgramStatus::Done,
            ProgramStatus::Error,
        ][status_idx];

        let encoded = encode_osc_7501(status, &message);
        prop_assert!(encoded.starts_with("\x1b]7501;"));
        prop_assert!(encoded.ends_with("\x1b\\"));

        // Payload between opening `\x1b]` and closing `\x1b\\` must contain zero control chars.
        let inner = &encoded[2..encoded.len() - 2];
        prop_assert!(inner.chars().all(|c| !c.is_control()));

        // Feeding the OSC 7501 sequence in arbitrary chunks leaves VtScreen untouched.
        let mut screen = VtScreen::new(4, 20, 4);
        feed_in_chunks(&mut screen, encoded.as_bytes(), &chunk_sizes);
        prop_assert_eq!(screen.screen_epoch, 0);
        prop_assert_eq!(screen.tail_text(4), "");
    }
}
