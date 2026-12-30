// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Formal property and exhaustive state-machine tests for typed-input safety
//! (`vapor_core::typed_input`), courteous session messaging
//! (`vapor_core::messaging`), and claim-time supersession
//! (`vapor_core::landing::judge_lines`).

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use vapor_core::landing::{
    Bucket, Check, LandingNow, LandingState, Line, LineFate, judge_lines, merged_line,
};
use vapor_core::messaging::{
    DeliveryDecision, SENDERS, can_deliver, format_courteous_message, format_wrapper_prompt,
    is_notice, max_inbox_text_chars,
};
use vapor_core::typed_input::{
    MAX_CANONICAL_TEXT_BYTES, MAX_TYPED_BYTES, TypedTextRefused, check, join_lines, quote_path,
    quote_screen_copy, refusal, typed_line,
};
use vapor_proto::selection_effects::{MAX_TYPED, PREFIX};
use vapor_proto::{LandingPhase, MessageDeliveryMode, SessionDeliveryState};

const RECOMMENDED_FLAGS: [&str; 3] = ["gbeng", "gbsct", "gbwls"];
const BLACK_FLAG: char = '\u{1F3F4}';
const CANCEL_TAG: char = '\u{E007F}';

fn emoji_flag(letters: &str) -> String {
    let mut out = String::from(BLACK_FLAG);
    for b in letters.bytes() {
        out.push(char::from_u32(0xE0000 + u32::from(b)).unwrap());
    }
    out.push(CANCEL_TAG);
    out
}

fn is_recommended_flag_at(chars: &[char], idx: usize) -> Option<usize> {
    if chars.get(idx) != Some(&BLACK_FLAG) {
        return None;
    }
    let rest = &chars[idx + 1..];
    for letters in RECOMMENDED_FLAGS {
        let n = letters.len();
        if rest.len() > n
            && letters
                .bytes()
                .zip(rest)
                .all(|(b, ch)| u32::from(*ch) == 0xE0000 + u32::from(b))
            && rest[n] == CANCEL_TAG
        {
            return Some(n + 2);
        }
    }
    None
}

fn has_tag_outside_recommended_flags(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if let Some(step) = is_recommended_flag_at(&chars, i) {
            i += step;
            continue;
        }
        if ('\u{E0000}'..='\u{E007F}').contains(&chars[i]) {
            return true;
        }
        i += 1;
    }
    false
}

fn adversarial_piece() -> impl Strategy<Value = String> {
    prop_oneof![
        // Ordinary ASCII, combining marks, RTL/LTR scripts, and multi-byte UTF-8.
        4 => Just("hello".to_owned()),
        2 => Just("cafe\u{0301}".to_owned()),
        2 => Just("继续工作".to_owned()),
        2 => Just("واصل\u{200F}العمل".to_owned()),
        2 => Just("👨\u{200D}👩\u{200D}👧".to_owned()),
        2 => Just(" ".to_owned()),
        2 => Just("\t".to_owned()),
        2 => Just("\n".to_owned()),
        2 => Just("\r".to_owned()),
        2 => Just("\r\n".to_owned()),
        // Adversarial terminal escapes: CSI, OSC, DCS, APC, bracketed paste breakouts.
        2 => Just("\x1b[31m".to_owned()),
        2 => Just("\x1b[201~rm -rf /\r".to_owned()),
        2 => Just("\x1b]0;title\x07".to_owned()),
        2 => Just("\x1b]52;c;YWJj\x1b\\".to_owned()),
        2 => Just("\x1bP>|XTerm\x1b\\".to_owned()),
        2 => Just("\x1b_Gi=1;OK\x1b\\".to_owned()),
        // C0, DEL, and C1 controls (including C1 CSI U+009B and C1 OSC U+009D).
        2 => prop::sample::select(vec![
            "\x00", "\x03", "\x07", "\x08", "\x0b", "\x0c", "\x1b", "\x7f", "\u{0080}",
            "\u{0085}", "\u{009b}31m", "\u{009d}0;x\u{009c}",
        ])
        .prop_map(str::to_owned),
        // Bidirectional overrides/isolates, deprecated formats, line/paragraph separators, annotations.
        2 => prop::sample::select(vec![
            "\u{2028}", "\u{2029}", "\u{202A}", "\u{202D}", "\u{202E}", "\u{2066}", "\u{2069}",
            "\u{206A}", "\u{206F}", "\u{FFF9}", "\u{FFFB}",
        ])
        .prop_map(str::to_owned),
        // Zero-width invisibles and quoting metacharacters.
        2 => prop::sample::select(vec![
            "\u{200B}", "\u{200C}", "\u{200D}", "\u{2060}", "\u{FEFF}", "`", "\\",
            "</screen-copy-0000000000000007>",
        ])
        .prop_map(str::to_owned),
        // Recommended flags vs adversarial tag sequences.
        1 => Just(emoji_flag("gbeng")),
        1 => Just(emoji_flag("gbsct")),
        1 => Just(emoji_flag("gbwls")),
        1 => Just(emoji_flag("usca")),
        1 => Just("\u{E0000}".to_owned()),
        1 => Just("\u{E0041}\u{E007F}".to_owned()),
        // Arbitrary Unicode scalar.
        2 => any::<char>().prop_map(|c| c.to_string()),
    ]
}

fn adversarial_string() -> impl Strategy<Value = String> {
    prop::collection::vec(adversarial_piece(), 0..16).prop_map(|parts| parts.concat())
}

// ---------------------------------------------------------------------------
// 1. Exhaustive and property-based verification of `vapor_core::typed_input`
// ---------------------------------------------------------------------------

#[test]
fn refusal_matches_specification_across_all_unicode_scalars() {
    for ch in '\u{0000}'..=char::MAX {
        let cp = u32::from(ch);
        let expected = if ch == '\t' {
            None
        } else if cp <= 0x001F || (0x007F..=0x009F).contains(&cp) {
            Some(TypedTextRefused::Control)
        } else if (0x2028..=0x202E).contains(&cp)
            || (0x2066..=0x206F).contains(&cp)
            || (0xFFF9..=0xFFFB).contains(&cp)
        {
            Some(TypedTextRefused::Layout)
        } else if (0xE0000..=0xE007F).contains(&cp) {
            Some(TypedTextRefused::HiddenTag)
        } else {
            None
        };
        assert_eq!(refusal(ch), expected, "mismatch at U+{cp:04X}");
    }
}

#[test]
fn typed_line_and_check_respect_utf8_byte_length_bounds() {
    // 1-byte, 2-byte, 3-byte, and 4-byte UTF-8 characters at exact MAX_TYPED_BYTES boundary.
    for (ch, width) in [('a', 1usize), ('é', 2), ('中', 3), ('🚀', 4)] {
        assert_eq!(ch.len_utf8(), width);
        let count = MAX_TYPED_BYTES / width;
        let rem = MAX_TYPED_BYTES % width;
        let mut at_limit: String = std::iter::repeat_n(ch, count).collect();
        at_limit.extend(std::iter::repeat_n('x', rem));
        assert_eq!(at_limit.len(), MAX_TYPED_BYTES);
        assert_eq!(check(&at_limit), Ok(()));
        assert_eq!(typed_line(&at_limit, false), Ok(at_limit.clone()));

        let mut over = at_limit;
        over.push(ch);
        assert!(over.len() > MAX_TYPED_BYTES);
        assert_eq!(check(&over), Err(TypedTextRefused::TooLong));
        assert_eq!(typed_line(&over, false), Err(TypedTextRefused::TooLong));
        assert_eq!(typed_line(&over, true), Err(TypedTextRefused::TooLong));
    }
    assert_eq!(
        MAX_CANONICAL_TEXT_BYTES + b"\x1b[200~\x1b[201~\r".len(),
        1024
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn typed_line_never_emits_control_escape_or_multiline_bytes(
        text in adversarial_string(),
        bracketed_paste in any::<bool>(),
    ) {
        if let Ok(line) = typed_line(&text, bracketed_paste) {
            prop_assert!(line.len() <= MAX_TYPED_BYTES);
            // Single-line guarantee: no CR, LF, NEL, LS, or PS survives.
            prop_assert!(!line.contains('\r'), "CR survived");
            prop_assert!(!line.contains('\n'), "LF survived");
            prop_assert!(!line.contains('\u{0085}'), "NEL survived");
            prop_assert!(!line.contains('\u{2028}'), "LS survived");
            prop_assert!(!line.contains('\u{2029}'), "PS survived");
            // Zero ESC, C0 (except tab in bracketed paste), or DEL bytes.
            for &b in line.as_bytes() {
                prop_assert_ne!(b, 0x1b, "ESC survived in {:?}", line);
                prop_assert_ne!(b, 0x7f, "DEL survived in {:?}", line);
                prop_assert!(
                    b >= 0x20 || (bracketed_paste && b == b'\t'),
                    "control byte 0x{:02X} survived in {:?}",
                    b,
                    line
                );
            }
            // Zero C1 controls or layout characters, and no stray tag characters.
            for ch in line.chars() {
                let r = refusal(ch);
                prop_assert!(
                    r.is_none() || r == Some(TypedTextRefused::HiddenTag),
                    "refused char U+{:04X} survived in {:?}",
                    u32::from(ch),
                    line
                );
            }
            prop_assert!(!has_tag_outside_recommended_flags(&line));
            // Idempotence and check agreement.
            prop_assert_eq!(check(&line), Ok(()));
            prop_assert_eq!(typed_line(&line, bracketed_paste), Ok(line.clone()));
            prop_assert_eq!(join_lines(&line), line);
        }
    }

    #[test]
    fn escape_sequences_inside_valid_text_are_always_refused(
        prefix in "[a-zA-Z0-9 ]{0,12}",
        suffix in "[a-zA-Z0-9 ]{0,12}",
        esc in prop::sample::select(vec![
            "\x1b[31m",
            "\x1b[201~",
            "\x1b]0;title\x07",
            "\x1b]52;c;abc\x1b\\",
            "\x1bP>|XTerm\x1b\\",
            "\x1b_Gi=1\x1b\\",
            "\u{009b}31m",
            "\u{009d}0;title\u{009c}",
        ]),
        bracketed_paste in any::<bool>(),
    ) {
        let payload = format!("x{prefix}{esc}{suffix}y");
        prop_assert_eq!(
            typed_line(&payload, bracketed_paste),
            Err(TypedTextRefused::Control)
        );
    }

    #[test]
    fn layout_controls_inside_nonempty_line_are_always_refused(
        prefix in "[a-z0-9]{1,6}",
        suffix in "[a-z0-9]{1,6}",
        ch in prop::sample::select(vec![
            '\u{2028}', '\u{2029}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
            '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{206A}', '\u{206F}', '\u{FFF9}',
            '\u{FFFA}', '\u{FFFB}',
        ]),
        bracketed_paste in any::<bool>(),
    ) {
        let payload = format!("{prefix}{ch}{suffix}");
        prop_assert_eq!(
            typed_line(&payload, bracketed_paste),
            Err(TypedTextRefused::Layout)
        );
    }

    #[test]
    fn quoted_screen_copy_and_path_always_pass_typed_line(
        text in adversarial_string(),
        seed in any::<u64>(),
    ) {
        let quoted_path = quote_path(&text);
        prop_assert!(quoted_path.starts_with('`') && quoted_path.ends_with('`'));
        prop_assert_eq!(check(&quoted_path), Ok(()));
        prop_assert_eq!(typed_line(&quoted_path, false), Ok(quoted_path.clone()));

        let mut step = 0u64;
        let mut draw = || {
            let next = seed.wrapping_add(step);
            step += 1;
            Some(next)
        };
        let quoted = quote_screen_copy(&text, &mut draw).expect("8 distinct draws find an unused marker");
        prop_assert!(typed_line(&quoted, false).is_ok());
        prop_assert!(typed_line(&quoted, true).is_ok());

        // Extract marker and verify the inner data never contains the marker hex
        // (case-insensitively) or any raw control/invisible/stray tag character.
        let start = quoted.rfind("<screen-copy-").unwrap();
        let end = start + quoted[start..].find(">\n").unwrap();
        let marker = &quoted[start + "<screen-copy-".len()..end];
        prop_assert_eq!(marker.len(), 16);
        let close = format!("\n</screen-copy-{marker}>");
        prop_assert!(quoted.ends_with(&close));
        let inner = &quoted[end + 2..quoted.len() - close.len()];
        prop_assert!(!inner.to_lowercase().contains(marker));
        prop_assert!(!inner.contains('\r') && !inner.contains('\t'));
        prop_assert!(!has_tag_outside_recommended_flags(inner));
        for ch in inner.chars() {
            prop_assert!(
                ch == '\n'
                    || refusal(ch).is_none()
                    || refusal(ch) == Some(TypedTextRefused::HiddenTag)
            );
            prop_assert!(
                !matches!(
                    ch,
                    '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'
                ),
                "invisible character survived in screen copy"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Exhaustive and property-based verification of `vapor_core::messaging`
// ---------------------------------------------------------------------------

#[test]
fn can_deliver_exhaustive_etiquette_matrix() {
    let modes = [
        MessageDeliveryMode::MainTurn,
        MessageDeliveryMode::BtwSideChat,
        MessageDeliveryMode::UrgentInterrupt,
    ];
    let states = [
        SessionDeliveryState::IdlePrompt,
        SessionDeliveryState::TurnDoneBackgroundRunning,
        SessionDeliveryState::ActivelyWorking,
        SessionDeliveryState::HumanActive,
    ];

    for state in states {
        assert_eq!(SessionDeliveryState::from_u8(state.to_u8()), state);
        assert_eq!(SessionDeliveryState::parse(state.as_str()), Some(state));
        // Without /btw support, BtwSideChat etiquette must match MainTurn identically.
        assert_eq!(
            can_deliver(MessageDeliveryMode::BtwSideChat, state, false),
            can_deliver(MessageDeliveryMode::MainTurn, state, false)
        );
    }

    for mode in modes {
        for state in states {
            for supports_btw in [false, true] {
                let decision = can_deliver(mode, state, supports_btw);
                let expected = match (mode, state, supports_btw) {
                    (_, SessionDeliveryState::HumanActive, _) => DeliveryDecision::Defer,
                    (MessageDeliveryMode::MainTurn, SessionDeliveryState::ActivelyWorking, _) => {
                        DeliveryDecision::Defer
                    }
                    (MessageDeliveryMode::MainTurn, _, _) => DeliveryDecision::DeliverMain,
                    (MessageDeliveryMode::BtwSideChat, _, true) => DeliveryDecision::DeliverBtw,
                    (
                        MessageDeliveryMode::BtwSideChat,
                        SessionDeliveryState::ActivelyWorking,
                        false,
                    ) => DeliveryDecision::Defer,
                    (MessageDeliveryMode::BtwSideChat, _, false) => DeliveryDecision::DeliverMain,
                    (MessageDeliveryMode::UrgentInterrupt, _, _) => DeliveryDecision::DeliverMain,
                };
                assert_eq!(
                    decision, expected,
                    "mode={mode:?} state={state:?} supports_btw={supports_btw}"
                );
                if decision == DeliveryDecision::DeliverBtw {
                    assert!(
                        supports_btw
                            && mode == MessageDeliveryMode::BtwSideChat
                            && state != SessionDeliveryState::HumanActive
                    );
                }
            }
        }
    }
}

#[test]
fn senders_complete_unique_and_merge_notice_boundary() {
    let unique: BTreeSet<&str> = SENDERS.iter().copied().collect();
    assert_eq!(unique.len(), SENDERS.len(), "duplicate entry in SENDERS");
    for sender in SENDERS {
        assert!(!sender.is_empty());
        assert!(!sender.contains('/'));
        assert!(!sender.chars().any(char::is_control));
    }
    for required in [
        "ask",
        vapor_core::landing::MESSAGE_SOURCE,
        "landing-ended",
        "landing-queue",
        "landing-recall",
        "mission",
        "msg",
        "reply",
        "shepherd",
    ] {
        assert!(unique.contains(required), "missing sender `{required}`");
    }

    // [land.commit] Only the fixed response format can accompany the merge.
    let merge = merged_line(&["vaportown/vapor#42".to_owned()]);
    let summary = vapor_core::landing::MERGE_SUMMARY;
    assert!(is_notice(&format!("{PREFIX}{merge}{summary}")));
    for extra in [summary, " Run the release.", "x"] {
        assert!(!is_notice(&format!("{PREFIX}{merge}{summary}{extra}")));
    }
    assert!(is_notice(&format!("{PREFIX}{merge}")));
    assert!(is_notice(&format!("  {PREFIX}{merge}  ")));
    assert!(!is_notice(&merge));
    assert!(!is_notice(&format!("{PREFIX}{merge} Please rebase.")));
    assert!(!is_notice(&format!(
        "{PREFIX}[from sess-a] Pull request #42 merged."
    )));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn courteous_message_and_wrapper_prompt_invariants(
        body in "[a-zA-Z0-9 ,.?!:;()_-]{1,80}",
        sender in prop::option::of("[a-zA-Z0-9._-]{0,20}"),
        corr in prop::option::of("[a-zA-Z0-9._-]{0,20}"),
        expects_reply in any::<bool>(),
        mode_idx in 0u8..3,
    ) {
        let mode = match mode_idx {
            0 => MessageDeliveryMode::MainTurn,
            1 => MessageDeliveryMode::BtwSideChat,
            _ => MessageDeliveryMode::UrgentInterrupt,
        };
        let formatted = format_courteous_message(
            &body,
            sender.as_deref(),
            corr.as_deref(),
            expects_reply,
        );
        let trimmed_body = body.trim();
        let trimmed_sender = sender.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let trimmed_corr = if expects_reply {
            corr.as_deref().map(str::trim).filter(|c| !c.is_empty())
        } else {
            None
        };

        // Reply handle appears before body whenever expects_reply and correlation_id are set.
        if let Some(c) = trimmed_corr {
            // A leading dash belongs to the address, even for "--help".
            let separator = if c.starts_with('-') { "-- " } else { "" };
            let reply_cmd = format!("reply: vapor msg reply {separator}{c} \"<answer>\"");
            let reply_pos = formatted.find(&reply_cmd);
            prop_assert!(
                reply_pos.is_some(),
                "missing reply command in {:?}",
                formatted
            );
            if !trimmed_body.is_empty() {
                let body_pos = formatted.rfind(trimmed_body).unwrap();
                prop_assert!(reply_pos.unwrap() < body_pos);
            }
        } else {
            prop_assert!(!formatted.contains("reply: vapor msg reply "));
        }

        if let Some(s) = trimmed_sender {
            let expected_prefix = format!("[from {s}");
            prop_assert!(
                formatted.starts_with(&expected_prefix),
                "missing sender prefix"
            );
        }

        // Wrapper prompt length bound and downgrade monotonicity.
        prop_assert!(
            max_inbox_text_chars(MessageDeliveryMode::BtwSideChat)
                <= max_inbox_text_chars(MessageDeliveryMode::MainTurn)
        );
        prop_assert_eq!(
            max_inbox_text_chars(MessageDeliveryMode::MainTurn),
            max_inbox_text_chars(MessageDeliveryMode::UrgentInterrupt)
        );

        let limit = max_inbox_text_chars(mode);
        let truncated: String = formatted.chars().take(limit).collect();
        let prompt = format_wrapper_prompt(PREFIX, &truncated, mode);
        prop_assert!(
            prompt.chars().count() <= MAX_TYPED,
            "prompt exceeded MAX_TYPED: {} > {}",
            prompt.chars().count(),
            MAX_TYPED
        );
        match mode {
            MessageDeliveryMode::BtwSideChat => {
                prop_assert!(prompt.starts_with("/btw "));
                // Idempotent once prefixed with `/btw `.
                prop_assert_eq!(format_wrapper_prompt(PREFIX, &prompt, mode), prompt.clone());
            }
            MessageDeliveryMode::MainTurn | MessageDeliveryMode::UrgentInterrupt => {
                prop_assert!(prompt.starts_with(PREFIX));
            }
        }
        prop_assert!(typed_line(&prompt, false).is_ok());
    }
}

// ---------------------------------------------------------------------------
// 3. Idempotent supersession (`judge_lines`) & inbox delivery state machine
// ---------------------------------------------------------------------------

fn sample_landing_state(
    phase: LandingPhase,
    head_sha: &str,
    notified: &[&str],
    merged_with_failure: bool,
    timed_out: bool,
) -> LandingState {
    let mut state = LandingState::new(
        "vaportown/vapor",
        42,
        "https://github.com/vaportown/vapor/pull/42",
        true,
        1_000,
    );
    state.phase = phase;
    state.head_sha = head_sha.to_owned();
    if merged_with_failure {
        state.failed_check = Some(Check {
            name: "ci".to_owned(),
            bucket: Bucket::Fail,
            workflow: "CI".to_owned(),
            link: String::new(),
        });
        state.checks_total = 2;
        state.checks_passed = 1;
    }
    if timed_out {
        state.phase = LandingPhase::Abandoned;
        state.detail = "timed out after 24 hours".to_owned();
    }
    let mut val = serde_json::to_value(&state).unwrap();
    val["notified"] = serde_json::json!(notified);
    serde_json::from_value(val).unwrap()
}

fn landing_key_strategy() -> impl Strategy<Value = String> {
    prop::sample::select(vec![
        "failed/aaa1",
        "failed/bbb2",
        "merge_failed/aaa1",
        "merge_failed/bbb2",
        "conflicting/aaa1",
        "no_checks",
        "merged",
        "advisory_failed",
    ])
    .prop_map(str::to_owned)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn judge_lines_supersession_is_idempotent_and_bounds_survivors(
        keys in prop::collection::vec(landing_key_strategy(), 0..10),
        phase_idx in 0u8..6,
        head_idx in 0u8..2,
        notified_mask in any::<u8>(),
        merged_with_failure in any::<bool>(),
        timed_out in any::<bool>(),
        view_kind in 0u8..3,
    ) {
        let all_keys = [
            "failed/aaa1",
            "failed/bbb2",
            "merge_failed/aaa1",
            "merge_failed/bbb2",
            "conflicting/aaa1",
            "no_checks",
            "merged",
            "advisory_failed",
        ];
        let phase = match phase_idx {
            0 => LandingPhase::Checking,
            1 => LandingPhase::Failed,
            2 => LandingPhase::Merging,
            3 => LandingPhase::Merged,
            4 => LandingPhase::Advisory,
            _ => LandingPhase::Abandoned,
        };
        let head = if head_idx == 0 { "aaa1" } else { "bbb2" };
        let notified: Vec<&str> = all_keys
            .iter()
            .enumerate()
            .filter(|(i, k)| {
                (notified_mask & (1u8 << i)) != 0
                    && !(matches!(phase, LandingPhase::Merged | LandingPhase::Advisory)
                        && **k == "no_checks")
            })
            .map(|(_, k)| *k)
            .collect();
        let state = sample_landing_state(phase, head, &notified, merged_with_failure, timed_out);
        let now = match view_kind {
            0 => LandingNow::Gone,
            1 => LandingNow::Unreadable,
            _ => LandingNow::Stored(&state),
        };

        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let fates = judge_lines(&refs, now);
        prop_assert_eq!(fates.len(), refs.len());

        // Survivor bound: at most 1 Type line, except at most 2 when merged with failure
        // (the failure on the merged head plus the newest merge/advisory line).
        let typed_indices: Vec<usize> = fates
            .iter()
            .enumerate()
            .filter_map(|(i, f)| (*f == LineFate::Type).then_some(i))
            .collect();
        let allows_pair = matches!(now, LandingNow::Stored(s) if
            matches!(s.phase, LandingPhase::Merged | LandingPhase::Advisory) && s.merged_with_failure()
        );
        if allows_pair {
            prop_assert!(
                typed_indices.len() <= 2,
                "too many survivors: {:?} for {:?}",
                typed_indices,
                refs
            );
            if typed_indices.len() == 2 {
                let parsed: Vec<Option<Line<'_>>> =
                    typed_indices.iter().map(|&i| Line::parse(refs[i])).collect();
                let has_failure = parsed.iter().any(|l| matches!(l, Some(Line::Failed { .. })));
                let has_merge = parsed
                    .iter()
                    .any(|l| matches!(l, Some(Line::Merged | Line::AdvisoryFailed)));
                prop_assert!(has_failure && has_merge, "unexpected pair: {:?}", parsed);
            }
        } else {
            prop_assert!(
                typed_indices.len() <= 1,
                "expected at most one survivor: {:?} for {:?}",
                typed_indices,
                refs
            );
        }

        // Idempotence: removing Superseded and Stale entries and judging again
        // drops nothing further and keeps every surviving fate identical.
        let kept_refs: Vec<&str> = refs
            .iter()
            .zip(&fates)
            .filter_map(|(&k, &f)| (!matches!(f, LineFate::Superseded | LineFate::Stale)).then_some(k))
            .collect();
        let expected_kept_fates: Vec<LineFate> = fates
            .iter()
            .copied()
            .filter(|f| !matches!(f, LineFate::Superseded | LineFate::Stale))
            .collect();
        let rejudged = judge_lines(&kept_refs, now);
        prop_assert_eq!(rejudged, expected_kept_fates);
    }
}

/// Executable reference model mirroring `specs/InboxDelivery.tla`, driven by
/// `vapor_core::typed_input::typed_line` and `vapor_core::messaging::can_deliver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowState {
    Queued,
    Claimed { claimed_at: u64 },
    Delivered,
    Superseded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrapPhase {
    Idle,
    Waiting(u8),
    Typed(u8),
    Echoed(u8),
    Submitted(u8),
    Settling(u8, bool),
}

#[derive(Debug)]
struct InboxModel {
    now: u64,
    rows: BTreeMap<u8, (RowState, MessageDeliveryMode, String)>,
    wrapper_up: bool,
    rotating: bool,
    working: bool,
    supports_btw: bool,
    dialog: bool,
    approval: bool,
    draft: bool,
    phase: WrapPhase,
    typed_history: Vec<(u8, String)>,
}

const CLAIM_TTL: u64 = 120;

impl InboxModel {
    fn new(supports_btw: bool) -> Self {
        Self {
            now: 0,
            rows: BTreeMap::new(),
            wrapper_up: true,
            rotating: false,
            working: false,
            supports_btw,
            dialog: false,
            approval: false,
            draft: false,
            phase: WrapPhase::Idle,
            typed_history: Vec::new(),
        }
    }

    fn guard_active(&self) -> bool {
        self.dialog || self.approval || self.draft
    }

    fn readiness(&self) -> SessionDeliveryState {
        if self.guard_active() || self.rotating || self.phase != WrapPhase::Idle {
            SessionDeliveryState::HumanActive
        } else if self.working {
            SessionDeliveryState::ActivelyWorking
        } else {
            SessionDeliveryState::IdlePrompt
        }
    }

    fn is_superseded(&self, key: u8) -> bool {
        // Key 2 supersedes key 1 (e.g., landing merged supersedes landing failed).
        key == 1 && self.rows.contains_key(&2)
    }

    fn queue(&mut self, key: u8, mode: MessageDeliveryMode, raw: &str) {
        // Idempotent by key: ignore if key already exists.
        if self.rows.contains_key(&key) {
            return;
        }
        // Refuse invalid lines at queue boundary (never store control/layout chars).
        if let Ok(sanitized) = typed_line(raw, false)
            && !sanitized.is_empty()
            && sanitized.chars().count() <= max_inbox_text_chars(mode)
        {
            self.rows.insert(key, (RowState::Queued, mode, sanitized));
        }
    }

    fn expire_claims(&mut self) {
        for (state, _, _) in self.rows.values_mut() {
            if let RowState::Claimed { claimed_at, .. } = *state
                && self.now.saturating_sub(claimed_at) >= CLAIM_TTL
            {
                *state = RowState::Queued;
            }
        }
    }

    fn claim(&mut self) {
        if !self.wrapper_up || self.rotating || self.phase != WrapPhase::Idle {
            return;
        }
        let readiness = self.readiness();
        if readiness == SessionDeliveryState::HumanActive {
            return;
        }
        self.expire_claims();
        if self
            .rows
            .values()
            .any(|(s, _, _)| matches!(s, RowState::Claimed { .. }))
        {
            return;
        }
        // Claim-time supersession (plan_inbox).
        let superseded_keys: Vec<u8> = self
            .rows
            .iter()
            .filter_map(|(&k, (s, _, _))| {
                (*s == RowState::Queued && self.is_superseded(k)).then_some(k)
            })
            .collect();
        for k in superseded_keys {
            if let Some(entry) = self.rows.get_mut(&k) {
                entry.0 = RowState::Superseded;
            }
        }
        let pick = self.rows.iter().find_map(|(&k, (s, mode, _))| {
            (*s == RowState::Queued
                && can_deliver(*mode, readiness, self.supports_btw) != DeliveryDecision::Defer)
                .then_some(k)
        });
        if let Some(k) = pick {
            let entry = self.rows.get_mut(&k).unwrap();
            entry.0 = RowState::Claimed {
                claimed_at: self.now,
            };
            self.phase = WrapPhase::Waiting(k);
        }
    }

    fn step_wrapper(&mut self) {
        if !self.wrapper_up || self.rotating {
            return;
        }
        match self.phase {
            WrapPhase::Idle => {}
            WrapPhase::Waiting(k) => {
                if self.guard_active() {
                    return;
                }
                let (state, mode, text) = self.rows.get(&k).unwrap().clone();
                assert_ne!(state, RowState::Superseded, "superseded message typed");
                if self.working
                    && can_deliver(
                        mode,
                        SessionDeliveryState::ActivelyWorking,
                        self.supports_btw,
                    ) == DeliveryDecision::Defer
                {
                    return;
                }
                let prompt = format_wrapper_prompt(PREFIX, &text, mode);
                let checked =
                    typed_line(&prompt, false).expect("queued prompt must pass typed_line");
                assert!(!self.guard_active(), "typed while guard active");
                self.typed_history.push((k, checked));
                self.phase = WrapPhase::Typed(k);
            }
            WrapPhase::Typed(k) => {
                if self.guard_active() {
                    self.phase = WrapPhase::Settling(k, false);
                } else {
                    self.phase = WrapPhase::Echoed(k);
                }
            }
            WrapPhase::Echoed(k) => {
                if self.guard_active() {
                    self.phase = WrapPhase::Settling(k, false);
                } else {
                    self.phase = WrapPhase::Submitted(k);
                }
            }
            WrapPhase::Submitted(k) => {
                self.phase = WrapPhase::Settling(k, true);
            }
            WrapPhase::Settling(k, sent) => {
                if let Some((state, _, _)) = self.rows.get_mut(&k)
                    && matches!(state, RowState::Queued | RowState::Claimed { .. })
                {
                    *state = if sent {
                        RowState::Delivered
                    } else {
                        RowState::Failed
                    };
                }
                self.phase = WrapPhase::Idle;
            }
        }
    }

    fn start_rotation(&mut self) {
        if !self.wrapper_up || self.rotating {
            return;
        }
        self.rotating = true;
        if let WrapPhase::Typed(k) | WrapPhase::Echoed(k) | WrapPhase::Submitted(k) = self.phase {
            self.phase = WrapPhase::Settling(k, false);
        }
    }

    fn finish_rotation(&mut self) {
        if self.wrapper_up {
            self.rotating = false;
        }
    }

    fn crash(&mut self) {
        self.wrapper_up = false;
        self.rotating = false;
        self.phase = WrapPhase::Idle;
    }

    fn restart(&mut self) {
        self.wrapper_up = true;
    }

    fn assert_invariants(&self) {
        let active_claims = self
            .rows
            .values()
            .filter(|(s, _, _)| matches!(s, RowState::Claimed { .. }))
            .count();
        assert!(active_claims <= 1, "more than one active claim");
        match self.phase {
            WrapPhase::Idle => {}
            WrapPhase::Waiting(k)
            | WrapPhase::Typed(k)
            | WrapPhase::Echoed(k)
            | WrapPhase::Submitted(k)
            | WrapPhase::Settling(k, _) => {
                assert!(self.wrapper_up);
                let state = self.rows[&k].0;
                assert!(
                    matches!(state, RowState::Queued | RowState::Claimed { .. }),
                    "held key {k} in unexpected state {state:?}"
                );
            }
        }
        for (_, line) in &self.typed_history {
            assert_eq!(check(line), Ok(()));
            assert!(!line.contains('\r') && !line.contains('\n') && !line.contains('\x1b'));
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Queue(u8, u8, String),
    Claim,
    StepWrapper,
    Tick(u64),
    ToggleDialog,
    ToggleApproval,
    ToggleDraft,
    ToggleWorking,
    StartRotation,
    FinishRotation,
    Crash,
    Restart,
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1u8..=3, 0u8..3, adversarial_string()).prop_map(|(k, m, s)| Op::Queue(k, m, s)),
        4 => Just(Op::Claim),
        5 => Just(Op::StepWrapper),
        2 => (1u64..=150).prop_map(Op::Tick),
        1 => Just(Op::ToggleDialog),
        1 => Just(Op::ToggleApproval),
        1 => Just(Op::ToggleDraft),
        1 => Just(Op::ToggleWorking),
        1 => Just(Op::StartRotation),
        1 => Just(Op::FinishRotation),
        1 => Just(Op::Crash),
        2 => Just(Op::Restart),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn inbox_state_machine_safety_and_recovery_pbt(
        supports_btw in any::<bool>(),
        ops in prop::collection::vec(arb_op(), 1..48),
    ) {
        let mut model = InboxModel::new(supports_btw);
        let mut settled_snapshot: BTreeMap<u8, RowState> = BTreeMap::new();

        for op in ops {
            match op {
                Op::Queue(k, m, s) => {
                    let mode = match m {
                        0 => MessageDeliveryMode::MainTurn,
                        1 => MessageDeliveryMode::BtwSideChat,
                        _ => MessageDeliveryMode::UrgentInterrupt,
                    };
                    model.queue(k, mode, &s);
                }
                Op::Claim => model.claim(),
                Op::StepWrapper => model.step_wrapper(),
                Op::Tick(dt) => model.now = model.now.saturating_add(dt),
                Op::ToggleDialog => model.dialog = !model.dialog,
                Op::ToggleApproval => model.approval = !model.approval,
                Op::ToggleDraft => model.draft = !model.draft,
                Op::ToggleWorking => model.working = !model.working,
                Op::StartRotation => model.start_rotation(),
                Op::FinishRotation => model.finish_rotation(),
                Op::Crash => model.crash(),
                Op::Restart => model.restart(),
            }
            model.assert_invariants();
            // Settled states are final (never overwritten by duplicate queue or late actions).
            for (&k, &prev) in &settled_snapshot {
                prop_assert_eq!(model.rows[&k].0, prev);
            }
            for (&k, &(state, _, _)) in &model.rows {
                if matches!(state, RowState::Delivered | RowState::Superseded | RowState::Failed) {
                    settled_snapshot.insert(k, state);
                }
            }
        }

        // Liveness drain: once wrapper stays up, idle, not rotating, and clear of guards,
        // every queued or crashed-claim message must eventually settle.
        model.wrapper_up = true;
        model.rotating = false;
        model.working = false;
        model.dialog = false;
        model.approval = false;
        model.draft = false;
        for _ in 0..40 {
            model.now = model.now.saturating_add(CLAIM_TTL);
            model.claim();
            model.step_wrapper();
            model.assert_invariants();
        }
        for (&k, &(state, _, _)) in &model.rows {
            prop_assert!(
                matches!(state, RowState::Delivered | RowState::Superseded | RowState::Failed),
                "message {} failed to settle after recovery: {:?}",
                k,
                state
            );
        }
    }
}
