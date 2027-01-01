// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::markdown::WebLink;

const REPORT: &str = "https://example.org/r?a=1&b=2#t";
const PULL: &str = "https://github.com/demo/app/pull/42";

fn ctrl(letter: char) -> Input {
    Input::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char(letter))
    })
}

fn send(s: &mut Screen, input: Input) -> Vec<Effect> {
    s.frame();
    s.effects();
    s.input(input, s.ms + HOLD + 2);
    s.frame();
    s.effects()
}

fn click(s: &mut Screen, label: &str) -> Vec<Effect> {
    let tap = tap_words(s.frame(), label).unwrap_or_else(|| panic!("{label}\n{}", text(s)));
    send(s, tap)
}

fn opens(effects: &[Effect]) -> Vec<(u64, &WebLink)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::OpenLink(id, link) => Some((*id, link)),
            _ => None,
        })
        .collect()
}

// [screen.fast] The link panel replaces every column, including the Updates grid.
#[test]
fn inspecting_an_address_keeps_only_the_open_reply_and_its_draft() {
    let mut home = sample::markdown();
    let link = format!("[Report]({REPORT})");
    home.sessions[0].summary = link.clone();
    for moment in &mut home.recent[0].moments {
        if moment.kind == vapor_proto::home::MomentKind::Said {
            moment.text.clone_from(&link);
        }
    }
    let mut s = on_a_day(home, 240, 40);
    s.frame();
    assert!(!s.look.wanted.is_empty());
    click(&mut s, "Report");
    assert!(text(&mut s).contains(REPORT));
    assert!(s.look.wanted.is_empty());
    // [screen.guard] The link owns Enter until dismissed, even if the
    // underlying prompt has focus. An overview must not cover that action.
    #[cfg(feature = "desktop")]
    assert!(!s.can_switch());
    send(&mut s, Input::Key(Key::plain(Code::Esc)));
    assert!(!s.look.wanted.is_empty());
    #[cfg(feature = "desktop")]
    assert!(s.can_switch());

    let mut s = replies::pinned(true, 240);
    s.home
        .recent
        .clone_from(&replies::finished_with(240, &link).home.recent);
    s.input(Input::Paste("Keep my draft".into()), 1_100);
    send(&mut s, ctrl('p'));
    assert!(text(&mut s).contains(REPORT));
    assert_eq!(s.look.wanted.selected(), Some("s0"));
    assert_eq!(s.look.wanted.sessions, ["s0"]);
    assert_eq!(s.look.wanted.drafts, ["s0"]);
    assert!(s.look.wanted.rows.is_empty());
}

// [sessions.chapters] [screen.widths]
#[test]
fn the_address_keeps_the_whole_pull_number_on_a_narrow_screen() {
    let address = "https://github.com/demo/vapor/pull/412";
    let mut s = replies::finished_with(40, &format!("[Release]({address})"));
    click(&mut s, "Release");
    let shown = text(&mut s);
    let rows: Vec<_> = shown.lines().map(str::trim).collect();
    assert!(
        rows.windows(2)
            .any(|pair| pair == ["https://github.com/", "demo/vapor/pull/412"]),
        "{shown}"
    );
    assert!(send(&mut s, ctrl('c')).contains(&Effect::Copy(address.into())));
}

// [sessions.chapters] [screen.guard] [screen.widths]
#[test]
fn both_readers_show_the_real_link_before_opening_and_restore_the_draft() {
    let answer = format!("See [Report]({REPORT}) or [PR]({PULL}).");
    for cols in [40, 60, 80, 120, 240] {
        let mut done = replies::finished_with(cols, &answer);
        let mut live = replies::pinned(true, cols);
        live.home.recent.clone_from(&done.home.recent);
        live.input(Input::Paste("Keep my draft".into()), 1_100);
        for s in [&mut live, &mut done] {
            assert!(opens(&click(s, "Report")).is_empty());
            assert!(text(s).contains(REPORT), "{cols}\n{}", text(s));
            assert!(opens(&send(s, Input::Paste("\nopen".into()))).is_empty());
            assert!(click(s, "Copy link").contains(&Effect::Copy(REPORT.into())));
            let effects = click(s, "Open link");
            let opened = opens(&effects);
            let [(id, link)] = opened.as_slice() else {
                panic!("{effects:?}")
            };
            assert_eq!(link.as_str(), REPORT);
            assert!(opens(&send(s, Input::Key(Key::plain(Code::Enter)))).is_empty());
            s.link_opened(*id, false);
            assert!(text(s).contains("Couldn’t open"), "{}", text(s));
            click(s, "Back");
            assert!(text(s).contains("Report"));
            assert_eq!(s.reading_session(), Some("s0"));
        }
        assert!(text(&mut live).contains("Keep my draft"));
    }
}

// [sessions.chapters] [screen.guard]
#[test]
fn tab_chooses_the_next_visible_link_and_waits_until_its_address_has_been_seen() {
    let mut s = replies::finished_with(80, &format!("[Report]({REPORT}) {PULL}"));
    send(&mut s, ctrl('o'));
    assert!(!text(&mut s).contains(REPORT));
    send(&mut s, ctrl('p'));
    assert!(text(&mut s).contains(REPORT));
    send(&mut s, Input::Key(Key::plain(Code::Tab)));
    assert!(text(&mut s).contains(PULL));
    s.input(Input::Key(Key::plain(Code::Enter)), s.ms + 1);
    assert!(opens(&s.effects()).is_empty());
    assert!(send(&mut s, ctrl('c')).contains(&Effect::Copy(PULL.into())));
    let effects = send(&mut s, Input::Key(Key::plain(Code::Enter)));
    let opened = opens(&effects);
    let [(id, link)] = opened.as_slice() else {
        panic!("{effects:?}")
    };
    assert_eq!(link.as_str(), PULL);
    send(&mut s, Input::Key(Key::plain(Code::Esc)));
    click(&mut s, "Report");
    s.link_opened(*id, false);
    assert!(!text(&mut s).contains("Couldn’t open"));
}

// [sessions.chapters] [screen.tap]
#[test]
fn a_drag_starting_on_a_link_copies_the_displayed_words() {
    let mut s = replies::finished_with(80, &format!("[Report]({REPORT}) follows"));
    let Some(Input::Tap { col, row }) = tap_words(s.frame(), "Report") else {
        panic!()
    };
    send(&mut s, Input::Press { col, row });
    send(&mut s, Input::Drag { col: col + 8, row });
    let effects = send(&mut s, Input::Release { col: col + 8, row });
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Copy(t) if t.contains("Report"))),
        "{effects:?}"
    );
    assert!(s.links.is_none());
}

// [sessions.chapters] [screen.guard]
#[test]
fn a_stopped_paste_and_a_near_miss_do_not_open_the_browser() {
    let mut s = replies::finished_with(40, &format!("[Report]({REPORT})"));
    let Some(Input::Tap { col, row }) = tap_words(s.frame(), "Report") else {
        panic!()
    };
    send(&mut s, Input::Press { col, row });
    send(&mut s, Input::Release { col, row });
    let Some(Input::Tap { col, row }) = tap_words(s.frame(), "Open link") else {
        panic!()
    };
    for tap in [
        Input::Tap { col: col - 1, row },
        Input::Tap { col, row: row + 1 },
    ] {
        assert!(opens(&send(&mut s, tap)).is_empty());
    }
    send(&mut s, Input::PasteStopped("unfinished".into()));
    assert!(s.paste_stopped());
    assert!(opens(&send(&mut s, Input::Key(Key::plain(Code::Enter)))).is_empty());
    assert!(opens(&send(&mut s, Input::Tap { col, row })).is_empty());
    send(&mut s, Input::PasteEnd);
    assert!(!s.paste_stopped());
    assert!(text(&mut s).contains("Open link"));
}

// [sessions.chapters] [screen.widths]
#[test]
fn a_long_address_scrolls_and_copies_in_full() {
    let url = format!("https://example.org/{}#end", "abcdef".repeat(300));
    let mut s = replies::finished_with(40, &format!("[Report]({url})"));
    click(&mut s, "Report");
    assert!(text(&mut s).contains("https://example.org/"));
    assert!(!text(&mut s).contains("Open link"));
    assert!(opens(&send(&mut s, Input::Key(Key::plain(Code::Enter)))).is_empty());
    send(
        &mut s,
        Input::Wheel {
            by: 1,
            col: 3,
            row: 3,
        },
    );
    assert!(!text(&mut s).contains("https://example.org/"));
    send(&mut s, Input::Key(Key::plain(Code::End)));
    assert!(text(&mut s).contains("#end"));
    assert!(click(&mut s, "Copy link").contains(&Effect::Copy(url)));
}
