// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::keys::Input;
use crate::link::FromDaemon;
use crate::sample;
use crate::screen::{Effect, Screen, parts};
use crate::targets;
use crate::view::{Code, Key, Tap};
use vapor_proto::home::{HomeChange, HomeEvent, HomeRequest, Now};

fn screen(home: &Home, style: Style, width: u16, rows: u16) -> Screen {
    let mut screen = Screen::new(parts(), None, None);
    screen.load_layout(style, false);
    screen.clock(sample::NOW, 0);
    screen.resize(width, rows);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home.clone()))), 0);
    screen.learned(0);
    screen.frame();
    screen.effects();
    screen
}

fn compare(frame: &Frame, home: &Home, style: Style) -> (Frame, Report) {
    let mut after = frame.clone();
    let report = apply(&mut after, home, style);
    assert!(report.safe && same_behavior(frame, &after));
    assert_eq!(report.eligible, report.hidden + report.visible);
    assert_eq!(report.visible, report.changes.len());
    assert_eq!(
        report.replaced,
        report
            .changes
            .iter()
            .filter(|c| !c.before.is_empty())
            .count()
    );
    for change in &report.changes {
        let at = frame.at(change.col, change.row).unwrap();
        let row = &after.rows[at];
        assert_eq!(row.key, change.session);
        assert_eq!(row.which, Which::Sessions);
        assert_ne!(row.region, Region::Side);
        let spot = row.spots.iter().find(|s| s.x == change.col).unwrap();
        assert_eq!(spot.what, What::Words(Safe::new(&change.after), Tone::Text));
        assert_eq!(spot.width as usize, change.after.len());
        assert!(spot.tap.is_none());
        assert!(
            row.spots
                .windows(2)
                .all(|pair| pair[0].x + pair[0].width <= pair[1].x)
        );
        for col in row.margins.from..row.margins.end() {
            let hit = |frame| targets::hit(frame, col, change.row);
            assert_eq!(hit(frame), hit(&after));
        }
    }
    (after, report)
}

fn at(report: &Report) -> Option<&Change> {
    report.changes.iter().find(|change| change.session == "s2")
}

// [screen.widths] [screen.tap]
#[test]
fn both_preferences_keep_the_targets_in_lists_and_tiles() {
    let home = sample::busy();
    let mut shown = [false; 2];
    let widths = [
        30, 40, 43, 50, 51, 52, 60, 68, 80, 91, 92, 93, 144, 218, 219, 220, 240, 300, 360,
    ];
    for width in widths {
        let height = if width >= 218 { 60 } else { 30 };
        let mut s = screen(&home, Style::Default, width, height);
        let frame = s.frame();
        assert_eq!(compare(frame, &home, Style::Default).0, *frame);
        let (_, checks) = compare(frame, &home, Style::Checks);
        let (_, pulls) = compare(frame, &home, Style::Pull);
        for change in checks.changes.iter().chain(&pulls.changes) {
            let row = &frame.rows[frame.at(change.col, change.row).unwrap()];
            shown[usize::from(row.region == Region::Tiles)] = true;
        }
        match width {
            60 | 68 => {
                let c = at(&checks).unwrap();
                assert_eq!((&*c.before, &*c.after), ("", "2/7"));
                assert_eq!(at(&pulls).unwrap().after, "#418");
            }
            92 | 144 | 218 => assert!(at(&checks).is_some_and(|c| c.before.is_empty()), "{width}"),
            _ => {}
        }
    }
    // Narrow search keeps its full-width rows and chapter targets.
    let mut s = screen(&home, Style::Default, 80, 30);
    input(&mut s, find(), 1_000);
    for style in [Style::Checks, Style::Pull] {
        let (after, report) = compare(s.frame(), &home, style);
        let change = at(&report).unwrap();
        assert!(change.before.is_empty());
        let row = &after.rows[after.at(change.col, change.row).unwrap()];
        shown[usize::from(row.region == Region::Tiles)] = true;
    }
    assert_eq!(shown, [true, true]);
}

fn checks(passed: u32, checks: u32) -> Now {
    Now {
        id: "s2".into(),
        live: vec![Live::Pull {
            repo: None,
            number: 418,
            state: PullState::Checking,
            passed,
            checks,
        }],
    }
}

#[test]
fn use_the_largest_count_to_decide_whether_to_hide_the_model() {
    let mut home = sample::busy();
    let mut positions = [None; 3];
    for passed in [9, 10, 11] {
        *home.live.iter_mut().find(|n| n.id == "s2").unwrap() = checks(passed, 11);
        for (i, (w, h)) in [(60, 30), (68, 30), (74, 30)].into_iter().enumerate() {
            let mut s = screen(&home, Style::Default, w, h);
            if w <= 68 {
                input(&mut s, find(), 1_000);
            }
            let (after, report) = compare(s.frame(), &home, Style::Checks);
            let change = at(&report);
            if i == 0 {
                assert!(change.is_none());
                assert_eq!(report.hidden, 1);
                assert_eq!(&after, s.frame());
            } else {
                assert_eq!(change.unwrap().after, format!("{passed}/11"));
                assert_eq!(report.replaced, usize::from(w == 68));
            }
            let xy = change.map(|c| (c.col, c.row));
            if passed == 9 {
                positions[i] = xy;
            }
            assert_eq!(positions[i], xy);
        }
    }
}

#[test]
fn only_unambiguous_valid_values_get_a_label() {
    let mut home = sample::busy();
    let mut s = screen(&home, Style::Default, 60, 30);
    let frame = s.frame();
    home.live.clear();
    let good = checks(2, 7);
    let bad = |number, state, passed, checks| Live::Pull {
        repo: None,
        number,
        state,
        passed,
        checks,
    };
    let one = |v| {
        vec![Now {
            id: "s2".into(),
            live: v,
        }]
    };
    for entries in [
        vec![],
        one(vec![Live::Doing("run".into())]),
        one([good.live.clone(), good.live.clone()].concat()),
        vec![good.clone(), good.clone()],
        vec![
            good.clone(),
            Now {
                id: "s2".into(),
                live: vec![],
            },
        ],
        vec![
            Now {
                id: "s2".into(),
                live: vec![],
            },
            good.clone(),
        ],
        vec![checks(8, 7)],
        one(vec![bad(0, PullState::Checking, 2, 7)]),
    ] {
        home.live = entries;
        for style in [Style::Pull, Style::Checks] {
            let (after, report) = compare(frame, &home, style);
            assert_eq!(after, *frame);
            assert_eq!(report.eligible, 0);
        }
    }
    for (state, passed, total) in [
        (PullState::Checking, 0, 0),
        (PullState::Failed, 5, 7),
        (PullState::Merged, 7, 7),
    ] {
        home.live = one(vec![bad(418, state, passed, total)]);
        assert_eq!(compare(frame, &home, Style::Checks).0, *frame);
        assert_eq!(
            at(&compare(frame, &home, Style::Pull).1).unwrap().after,
            "#418"
        );
    }
}

#[test]
fn cards_omit_logins_and_a_search_never_replaces_an_ultra_label() {
    let mut home = sample::busy();
    let s2_login = home.session("s2").unwrap().login.clone();
    let login = home
        .usage
        .logins
        .iter_mut()
        .find(|l| Some(&l.id) == s2_login.as_ref())
        .unwrap();
    login.code = "Opus".into();
    let mut s = screen(&home, Style::Default, 60, 30);
    let (after, report) = compare(s.frame(), &home, Style::Checks);
    let change = at(&report).unwrap();
    let row = &after.rows[after.at(change.col, change.row).unwrap()];
    assert!(
        !row.spots
            .iter()
            .any(|s| matches!(&s.what,What::Words(t,_) if t.as_str().contains("Opus")))
    );
    home.live = vec![checks(2, 7)];
    // An earlier daemon spells Ultra as an effort rather than a separate switch.
    for switch in [true, false] {
        let session = home.sessions.iter_mut().find(|s| s.id == "s2").unwrap();
        session.ultra = switch;
        if !switch {
            session.effort = Some(vapor_proto::home::Effort::Ultra);
        }
        for w in [60, 68, 80] {
            let mut screen = screen(&home, Style::Default, w, 40);
            input(&mut screen, find(), 1_000);
            let frame = screen.frame();
            assert_eq!(compare(frame, &home, Style::Checks).0, *frame);
            assert_eq!(compare(frame, &home, Style::Pull).0, *frame);
        }
    }
}

// A new table column once let a continuation take the place of the next session
// at 43 by 18. Exercise the same search and the production hit resolver.
#[test]
fn wrapped_titles_in_search_keep_their_stops() {
    let home = sample::busy();
    let mut s = screen(&home, Style::Default, 43, 18);
    input(&mut s, find(), 1_000);
    let frame = s.frame();
    let (after, _) = compare(frame, &home, Style::Checks);
    let y = after.rows.iter().find(|row| row.key == "s2").unwrap().y;
    let target = targets::hit(&after, 0, y).unwrap();
    assert_eq!(target.tap.0, "chapters s2");
    let mut moved = after.clone();
    moved
        .rows
        .insert(target.row, after.rows[target.row - 1].clone());
    assert!(!same_behavior(frame, &moved));
    let mut wrong = after.clone();
    wrong.rows[target.row]
        .spots
        .iter_mut()
        .find(|spot| spot.tap.as_ref() == Some(&target.tap))
        .unwrap()
        .tap = Some(Tap("open s0".into()));
    assert_ne!(targets::hit(&wrong, 0, y), Some(target));
    assert!(!same_behavior(frame, &wrong));
}

#[test]
fn reject_edits_outside_the_one_available_word() {
    let home = sample::busy();
    let mut s = screen(&home, Style::Default, 60, 30);
    let frame = s.frame();
    let (after, report) = compare(frame, &home, Style::Checks);
    let c = at(&report).unwrap();
    let row = frame.at(c.col, c.row).unwrap();
    let index = after.rows[row]
        .spots
        .iter()
        .position(|s| s.x == c.col)
        .unwrap();
    let reject = |change: &dyn Fn(&mut Frame)| {
        let mut wrong = after.clone();
        change(&mut wrong);
        assert!(!same_behavior(frame, &wrong));
    };
    reject(&|f| f.rows[row].tap = Some(Tap("open s0".into())));
    reject(&|f| f.rows[row].spots[index].tap = Some(Tap("open s0".into())));
    reject(&|f| f.rows[row].spots[index].x -= 1);
    reject(&|f| f.rows[row].spots[index].width += 1);
    reject(&|f| f.rows[row].spots[1].width += 1);
    reject(&|f| f.rows[row].marked = !f.rows[row].marked);
    reject(&|f| f.rows[row].y += 1);
    reject(&|f| f.whole = !f.whole);
    reject(&|f| {
        f.rows
            .iter_mut()
            .find(|r| r.which == Which::Queue && !r.spots.is_empty())
            .unwrap()
            .spots
            .clear()
    });
    reject(&|f| {
        f.rows
            .iter_mut()
            .find(|r| r.form == Form::Foot)
            .unwrap()
            .spots
            .clear()
    });
    for text in ["0/0", "9/7", "02/7", "#0", "#01", "approve"] {
        reject(&|f| {
            let badge = &mut f.rows[row].spots[index];
            badge.width = text.len() as u16;
            badge.what = What::Words(Safe::new(text), Tone::Text);
        });
    }
    // Only the full-width search can replace a model. A stale model
    // marker must still cancel the entire proposed change.
    input(&mut s, find(), 1_000);
    let frame = s.frame();
    let (_, report) = compare(frame, &home, Style::Checks);
    let change = at(&report).unwrap();
    assert_eq!(change.before, "Opus");
    let row = frame.at(change.col, change.row).unwrap();
    let index = frame.rows[row]
        .spots
        .iter()
        .position(|s| s.x == change.col)
        .unwrap();
    let mut stale = frame.clone();
    stale.rows[row].spots[index].what = What::Words(Safe::new("private"), Tone::Dim);
    let before = stale.clone();
    let result = apply(&mut stale, &home, Style::Checks);
    assert!(!result.safe && result.changes.is_empty());
    assert_eq!(stale, before);
}

fn find() -> Input {
    Input::Key(Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    })
}

fn input(s: &mut Screen, key: Input, ms: u64) -> Vec<Effect> {
    s.input(key, ms);
    s.settle(ms);
    s.frame();
    s.effects()
}

fn opens(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Ask(_, HomeRequest::Open { session, .. }) => Some(session.as_str()),
            _ => None,
        })
        .collect()
}

fn pair(style: Style) -> [Screen; 2] {
    let home = sample::busy();
    [Style::Default, style].map(|s| screen(&home, s, 60, 30))
}

fn step([stock, styled]: &mut [Screen; 2], run: impl Fn(&mut Screen)) -> Vec<Effect> {
    run(stock);
    run(styled);
    assert!(same_behavior(stock.frame(), styled.frame()));
    assert_eq!(stock.saved_parts(), styled.saved_parts());
    let effects = stock.effects();
    assert_eq!(effects, styled.effects());
    effects
}

// [screen.tap] [sessions.search]
#[test]
fn key_and_tap_open_the_same_session_on_each_layout() {
    for style in [Style::Checks, Style::Pull] {
        let mut screens = pair(style);
        for (key, ms) in [(find(), 1000), (Input::Paste("rate limits".into()), 2000)] {
            step(&mut screens, |s| {
                s.input(key.clone(), ms);
                s.settle(ms);
            });
        }
        let sent = step(&mut screens, |s| {
            s.input(Input::Key(Key::plain(Code::Enter)), 3000);
            s.settle(3000);
        });
        assert!(opens(&sent).is_empty());
        assert!(screens.iter().all(|s| s.reading_session() == Some("s2")));
        let mut screens = pair(style);
        let (_, report) = compare(screens[0].frame(), &sample::busy(), style);
        let change = at(&report).unwrap();
        let sent = step(&mut screens, |s| {
            s.input(
                Input::Tap {
                    col: change.col,
                    row: change.row,
                },
                1000,
            );
            s.settle(1000);
        });
        assert!(opens(&sent).is_empty());
        assert!(screens.iter().all(|s| s.reading_session() == Some("s2")));
    }
}

// [sessions.live]
#[test]
fn resizing_and_reopening_after_a_gap_preserve_the_request_and_draft() {
    const DRAFT: &str = "Review the upload test 🔎";
    let mut screens = pair(Style::Checks);
    step(&mut screens, |s| s.input(Input::Paste(DRAFT.into()), 1000));
    for (w, h) in [
        (218, 60),
        (60, 30),
        (91, 30),
        (92, 30),
        (144, 40),
        (219, 60),
        (315, 60),
        (30, 20),
        (60, 30),
    ] {
        step(&mut screens, |s| s.resize(w, h));
        assert_eq!(screens[1].saved_parts()["prompt"]["field"]["text"], DRAFT);
        assert!(screens[1].frame().rows.iter().any(|r| r.cursor.is_some()));
        if matches!(w, 218 | 315) {
            let (_, report) = compare(screens[0].frame(), &sample::busy(), Style::Checks);
            let change = at(&report).unwrap();
            step(&mut screens, |s| {
                s.input(
                    Input::Point {
                        col: change.col,
                        row: change.row,
                    },
                    2000,
                )
            });
            let preview = screens[1]
                .frame()
                .rows
                .iter()
                .any(|r| r.region == Region::Side && r.which == Which::Queue);
            assert_eq!(preview, w == 315);
        }
    }
    let shows = |s: &mut Screen, word: &str| {
        s.frame().rows.iter().any(|r| {
            r.key == "s2"
                && r.spots
                    .iter()
                    .any(|s| matches!(&s.what,What::Words(t,Tone::Text) if t.as_str()==word))
        })
    };
    for (version, passed, ms) in [(2, 6, 3000), (4, 1, 4000), (3, 3, 5000)] {
        let sent = step(&mut screens, |s| {
            let change = HomeChange {
                version,
                live: vec![checks(passed, 7)],
                ..Default::default()
            };
            s.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(change))), ms);
            s.settle(ms + 300);
        });
        assert_eq!(
            sent.iter().filter(|e| **e == Effect::Reopen).count(),
            usize::from(version == 4)
        );
        assert!(shows(&mut screens[1], "6/7"));
    }
    step(&mut screens, |s| {
        let mut home = sample::busy();
        home.version = 5;
        *home.live.iter_mut().find(|n| n.id == "s2").unwrap() = checks(4, 7);
        s.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 6000);
        s.settle(6300);
    });
    assert!(shows(&mut screens[1], "4/7"));
    assert_eq!(screens[1].saved_parts()["prompt"]["field"]["text"], DRAFT);
}

#[test]
fn keeping_the_model_shows_either_detail_only_in_a_gap() {
    let mut home = sample::busy();
    home.live.retain(|now| now.id == "s2");
    for (w, h, search) in [(60, 30, true), (60, 30, false), (74, 30, false)] {
        let mut s = screen(&home, Style::Default, w, h);
        if search {
            input(&mut s, find(), 1_000);
        }
        let original = s.frame();
        for style in [Style::Checks, Style::Pull] {
            let mut after = original.clone();
            let result = fit(&mut after, &home, style, true);
            assert!(result.safe && same_behavior(original, &after));
            assert_eq!((result.eligible, result.replaced), (1, 0));
            let (alternative, report) = compare(original, &home, style);
            if search {
                assert_eq!((result.visible, result.hidden), (0, 1));
                assert!(result.changes.is_empty());
                assert_eq!(&after, original);
                assert_eq!(report.replaced, 1);
            } else {
                assert_eq!((result.visible, result.hidden), (1, 0));
                assert!(at(&result).unwrap().before.is_empty());
                assert_eq!(after, alternative);
                assert_eq!(result, report);
            }
        }
    }
}
