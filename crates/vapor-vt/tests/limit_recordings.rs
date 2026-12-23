// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Antigravity CLI 1.6.3 against a stand-in service with made-up names.

use vapor_vt::{AntigravityState, VtScreen, antigravity_limit_id, classify_antigravity};

fn replay(bytes: &[u8]) -> VtScreen {
    let mut screen = VtScreen::new(40, 120, 0);
    screen.feed(bytes);
    screen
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
        assert!(screen.antigravity_limit().is_none());
        assert!(antigravity_limit_id(&screen).is_none());
        screen.feed(end);
        assert_eq!(
            classify_antigravity(&screen),
            AntigravityState::UsageLimitRefusal
        );
        assert!(antigravity_limit_id(&screen).is_some());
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
