// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::{layout::What, paint::Canvas, sample, theme::Theme};
use vapor_proto::home::{Live, Now, PullState};

fn busy(cols: u16, rows: u16) -> Screen {
    let mut s = Screen::new(parts(), None, None);
    s.clock(sample::NOW, 0);
    s.resize(cols, rows);
    s.daemon(
        FromDaemon::Event(HomeEvent::All(Box::new(sample::busy()))),
        0,
    );
    s.learned(0);
    s.frame();
    s.effects();
    s
}

fn key(code: Code) -> Input {
    Input::Key(Key::plain(code))
}
fn ctrl(c: char) -> Input {
    Input::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char(c))
    })
}

fn draw(s: &mut Screen) -> String {
    let rows = s.rows;
    Canvas::new(s.frame(), rows, &Theme::default()).grid.text()
}

fn step(s: &mut Screen, input: Input, ms: u64) -> String {
    s.input(input, ms);
    s.settle(ms);
    let words = draw(s);
    for effect in s.effects() {
        assert!(
            matches!(
                effect,
                Effect::Ask(_, HomeRequest::Look { .. } | HomeRequest::FindClosed { .. })
            ),
            "unexpected {effect:?}"
        );
    }
    words
}

fn tap(s: &Screen, action: &str) -> Input {
    s.frame
        .rows
        .iter()
        .find_map(|row| {
            row.spots.iter().find_map(|spot| {
                (spot.tap.as_ref()?.0 == action).then_some(Input::Tap {
                    row: row.y,
                    col: spot.x + spot.width / 2,
                })
            })
        })
        .unwrap_or_else(|| panic!("no target for {action} at {}x{}", s.cols, s.rows))
}

// [screen.widths] [screen.tap]
#[test]
fn preview_cancel_and_commit_use_the_same_fitted_labels() {
    for (width, height) in [
        (40, 24),
        (60, 30),
        (80, 30),
        (91, 30),
        (92, 30),
        (144, 40),
        (218, 60),
        (219, 60),
    ] {
        let mut s = busy(width, height);
        let draft = "Review 東京 🔎";
        step(&mut s, Input::Paste(draft.into()), 500);
        let saved = s.saved_parts();
        let original = s.frame().clone();
        let mut expected = original.clone();
        let report = crate::appearance::apply(&mut expected, &s.home, Style::Checks);
        let page = step(&mut s, ctrl('o'), 1000);
        assert!(
            page.contains("Esc cancel") && page.contains("Enter apply"),
            "{page}"
        );
        if width == 60 {
            assert!(page.contains("space → 2/7"), "{page}");
        }
        if width == 92 {
            assert_eq!((report.visible, report.hidden), (1, 0));
            assert!(page.contains("1 shown · 0 won’t fit"));
        }
        assert!(step(&mut s, key(Code::Tab), 1500).contains("Before"));
        assert!(step(&mut s, key(Code::Tab), 2000).contains("After"));
        step(&mut s, key(Code::Enter), 2600);
        assert!(s.reviewing());
        step(&mut s, key(Code::Esc), 2700);
        step(&mut s, key(Code::Esc), 2800);
        assert_eq!(s.layout.style, Style::Default);
        assert!(s.take_layout().is_none());
        assert_eq!(s.saved_parts(), saved);
        assert!(
            s.frame() == &original,
            "cancel changed the frame at {width}"
        );
        step(&mut s, ctrl('o'), 3200);
        let apply = tap(&s, "apply");
        step(&mut s, apply, 3800);
        assert_eq!(s.take_layout(), Some((Style::Checks, false)));
        assert!(
            s.frame() == &expected,
            "committed a different layout at {width}"
        );
        assert_eq!(s.saved_parts(), saved);
        s.layout_stored(true);
        let again = step(&mut s, ctrl('o'), 4500);
        assert!(again.contains("In use   PR checks"), "{again}");
        step(&mut s, key(Code::Enter), 5000);
        assert_eq!(s.take_layout(), Some((Style::Default, false)));
        assert!(
            s.frame() == &original,
            "restore changed the frame at {width}"
        );
    }
}

// [screen.guard] [queue.answer-once]
#[test]
fn no_input_or_held_enter_can_approve_or_launch_through_the_review() {
    let mut s = busy(60, 30);
    step(&mut s, Input::Paste("Keep this".into()), 500);
    let pending =
        s.frame
            .rows
            .iter()
            .find_map(|r| {
                r.spots.iter().find_map(|p| {
                    matches!(&p.what, What::Words(t,_) if t.as_str().contains("Allow once"))
                        .then_some(Input::Tap {
                            col: p.x + 1,
                            row: r.y,
                        })
                })
            })
            .unwrap();
    let saved = s.saved_parts();
    step(&mut s, ctrl('o'), 1000);
    step(&mut s, key(Code::Enter), 1399);
    assert!(s.reviewing());
    step(&mut s, pending, 1500);
    step(&mut s, Input::Paste("ignore\n".into()), 1600);
    step(&mut s, key(Code::Char('3')), 2000);
    step(&mut s, key(Code::Enter), 2399);
    assert!(s.reviewing());
    step(&mut s, key(Code::Enter), 2400);
    assert_eq!(s.take_layout(), Some((Style::Pull, false)));
    step(&mut s, key(Code::Enter), 2410);
    assert_eq!(s.saved_parts(), saved);
    s.layout_stored(false);
    assert!(draw(&mut s).contains("save it"));
}

// [screen.widths] [screen.guard]
#[test]
fn changed_checks_resize_and_a_missed_update_require_another_review() {
    let mut s = busy(60, 30);
    step(&mut s, ctrl('o'), 1000);
    let change = |version, passed| {
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version,
            live: vec![Now {
                id: "s2".into(),
                live: vec![Live::Pull {
                    repo: None,
                    number: 418,
                    state: PullState::Checking,
                    checks: 7,
                    passed,
                }],
            }],
            ..HomeChange::default()
        })))
    };
    s.daemon(change(2, 5), 2000);
    s.settle(2500);
    assert!(draw(&mut s).contains("5/7"));
    step(&mut s, key(Code::Enter), 2600);
    assert!(s.reviewing());
    s.resize(144, 40);
    draw(&mut s);
    step(&mut s, key(Code::Enter), 2601);
    assert!(s.reviewing());
    s.daemon(change(4, 6), 3200);
    s.settle(3500);
    assert!(s.effects().iter().any(|e| matches!(e, Effect::Reopen)));
    step(&mut s, key(Code::Enter), 4100);
    assert!(s.reviewing());
    let mut home = sample::busy();
    home.version = 5;
    s.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 5000);
    s.settle(5100);
    draw(&mut s);
    step(&mut s, key(Code::Enter), 5600);
    assert_eq!(s.take_layout(), Some((Style::Checks, false)));
}

// [screen.person-only]
#[test]
fn a_layout_contains_only_the_validated_preference() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session-layout");
    assert_eq!(Style::read(dir.path()).unwrap(), (Style::Default, false));
    for style in CHOICES {
        style.store(dir.path(), false).unwrap();
        assert_eq!(Style::read(dir.path()).unwrap(), (style, false));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), style.name());
    }
    Style::Checks.store(dir.path(), true).unwrap();
    assert_eq!(Style::read(dir.path()).unwrap(), (Style::Checks, true));
    for bad in [
        "",
        "default:keep",
        "pull:keep:keep",
        "pull\nrun",
        "checks anything",
        "checks\u{0}",
        "checks\t",
        "checks plus a very long unrecognized suffix",
    ] {
        std::fs::write(&file, bad).unwrap();
        assert!(Style::read(dir.path()).is_err());
    }
    Style::Checks.store(dir.path(), false).unwrap();
    assert_eq!(Style::read(dir.path()).unwrap(), (Style::Checks, false));
}

// [screen.widths]
#[test]
fn tab_preserves_search_and_clicking_a_choice_is_equivalent_to_the_keyboard() {
    let mut a = busy(92, 30);
    let mut b = busy(92, 30);
    for screen in [&mut a, &mut b] {
        step(screen, ctrl('f'), 1000);
        step(screen, Input::Paste("rate limits".into()), 1600);
        step(screen, ctrl('o'), 2200);
    }
    let hit = tap(&a, "pull");
    step(&mut a, hit, 2800);
    step(&mut b, key(Code::Right), 2800);
    assert!(a.frame() == b.frame());
    for screen in [&mut a, &mut b] {
        step(screen, key(Code::Tab), 3300);
        step(screen, key(Code::Tab), 3800);
        step(screen, key(Code::Tab), 4300);
        step(screen, key(Code::Enter), 4800);
        assert_eq!(screen.take_layout(), Some((Style::Pull, false)));
        assert!(draw(screen).contains("rate limits"));
    }
    assert!(a.frame() == b.frame());
}

// [screen.widths]
#[test]
fn keep_model_allows_a_count_only_in_free_space_and_can_be_changed_alone() {
    let mut screen = busy(60, 30);
    step(&mut screen, ctrl('f'), 500);
    step(&mut screen, ctrl('o'), 1000);
    assert!(draw(&mut screen).contains("Opus → 2/7"));
    let hit = tap(&screen, "model");
    step(&mut screen, hit, 1600);
    assert!(!draw(&mut screen).contains("Opus → 2/7"));
    step(&mut screen, key(Code::Enter), 2200);
    assert_eq!(screen.take_layout(), Some((Style::Checks, true)));
    assert!(draw(&mut screen).contains("Opus"));
    screen.layout_stored(true);
    step(&mut screen, ctrl('o'), 2800);
    step(&mut screen, key(Code::Char('2')), 3400);
    assert!(draw(&mut screen).contains("in use."));
    step(&mut screen, key(Code::Char('m')), 4000);
    step(&mut screen, key(Code::Enter), 4600);
    assert_eq!(screen.take_layout(), Some((Style::Checks, false)));
    assert!(draw(&mut screen).contains("2/7"));
}

// [screen.tap] [screen.guard]
#[test]
fn a_trial_tap_in_both_views_names_the_same_session_without_opening_it() {
    let mut s = busy(218, 60);
    let mut styled = s.frame().clone();
    let report = fit(&mut styled, &s.home, Style::Checks, false);
    let label = report.changes.iter().find(|r| r.session == "s2").unwrap();
    let point = Input::Tap {
        col: label.col,
        row: label.row,
    };
    let saved = s.saved_parts();
    step(&mut s, ctrl('o'), 1000);
    step(&mut s, key(Code::Tab), 1500);
    let before = step(&mut s, point.clone(), 2000);
    assert!(before.contains("Target · Add rate limits"), "{before}");
    let after = step(&mut s, key(Code::Tab), 2500);
    assert!(after.contains("Target · Add rate limits"));
    step(&mut s, key(Code::Down), 2600);
    assert_ne!(
        s.layout.review.as_ref().unwrap().inspected.as_deref(),
        Some("s2")
    );
    let tried = step(&mut s, point, 3100);
    assert!(tried.contains("Target · Add rate limits"), "{tried}");
    assert_eq!(
        s.layout.review.as_ref().unwrap().inspected.as_deref(),
        Some("s2")
    );
    step(&mut s, key(Code::Enter), 3600);
    step(&mut s, ctrl('o'), 3700);
    assert_eq!(s.saved_parts(), saved);
    assert!(s.take_layout().is_none());
}

// [screen.widths] Ordinary cards keep the client badge. Only an expanded
// search row can trade its visible model for the check count.
#[test]
fn a_model_can_only_be_replaced_in_search() {
    for (cols, rows, search, with_count, kept_count) in [
        (60, 30, true, true, false),
        (74, 30, true, true, true),
        (60, 30, false, true, true),
        (92, 30, false, true, true),
        (144, 40, false, true, true),
        (218, 60, false, true, true),
    ] {
        let mut s = busy(cols, rows);
        if search {
            step(&mut s, ctrl('f'), 500);
        }
        let original_model = search;
        let title = |s: &mut Screen| {
            let card = s.frame().rows.iter().filter(|r| r.key == "s2");
            let rows: Vec<_> = card.map(|r| usize::from(r.y)).collect();
            let drawn = draw(s);
            rows.iter()
                .map(|&y| drawn.lines().nth(y).unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let original = title(&mut s);
        assert_eq!(
            original.contains("Opus"),
            original_model,
            "{cols} {original}"
        );
        step(&mut s, ctrl('o'), 1000);
        step(&mut s, key(Code::Tab), 1500);
        step(&mut s, key(Code::Tab), 2000);
        let after = title(&mut s);
        assert_eq!(after.contains("2/7"), with_count, "{cols} {after}");
        assert_eq!(after.contains("Opus"), cols == 74, "{cols} {after}");
        step(&mut s, key(Code::Tab), 2500);
        step(&mut s, key(Code::Char('m')), 3000);
        step(&mut s, key(Code::Tab), 3500);
        step(&mut s, key(Code::Tab), 4000);
        let protected = title(&mut s);
        assert_eq!(protected.contains("2/7"), kept_count, "{cols} {protected}");
        assert_eq!(
            protected.contains("Opus"),
            original_model,
            "{cols} {protected}"
        );
    }
}

// [screen.guard] [screen.widths]
#[test]
fn a_count_waiting_for_the_next_refresh_must_be_seen_before_acceptance() {
    for click in [false, true] {
        for changed in [false, true] {
            let mut s = busy(60, 30);
            step(&mut s, ctrl('o'), 1000);
            let update = |version, passed| {
                FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
                    version,
                    live: vec![Now {
                        id: "s2".into(),
                        live: vec![Live::Pull {
                            repo: None,
                            number: 418,
                            state: PullState::Checking,
                            checks: 7,
                            passed,
                        }],
                    }],
                    ..HomeChange::default()
                })))
            };
            // The first delivery starts the word pacing timer without changing the review.
            s.daemon(update(2, 2), 2000);
            assert!(draw(&mut s).contains("space → 2/7"));
            s.daemon(update(3, if changed { 4 } else { 2 }), 2050);
            assert!(s.words_due.is_some());
            let apply = if click {
                tap(&s, "apply")
            } else {
                key(Code::Enter)
            };
            let drawn = step(&mut s, apply.clone(), 2060);
            if changed {
                assert!(s.reviewing(), "accepted an unseen value on click={click}");
                assert!(s.take_layout().is_none());
                assert!(drawn.contains("space → 4/7"), "{drawn}");
                step(&mut s, apply.clone(), 2459);
                assert!(s.reviewing());
                step(&mut s, apply, 2460);
            }
            assert_eq!(s.take_layout(), Some((Style::Checks, false)));
        }
    }
}

// [screen.guard] [screen.letters]
#[test]
fn the_visible_preview_keeps_its_own_shortcuts() {
    for cols in [40, 60, 144] {
        let mut s = busy(cols, 30);
        step(&mut s, key(Code::Char('?')), 1000);
        let issue = step(&mut s, ctrl('b'), 2000);
        assert!(issue.contains("Steps to reproduce"), "{issue}");
        assert_eq!(step(&mut s, ctrl('o'), 3000), issue);
        assert!(!s.reviewing());
        step(&mut s, key(Code::Esc), 4000);
        let review = step(&mut s, ctrl('o'), 5000);
        assert!(s.reviewing());
        assert_eq!(step(&mut s, ctrl('b'), 6000), review);
        step(&mut s, key(Code::Esc), 7000);
        assert!(!s.reviewing() && s.help.is_none());
        assert!(s.take_layout().is_none());
    }
}
