// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{MissionState, TurnEnd};

fn short_lists() -> Home {
    let mut home = sample::busy();
    home.needs.clear();
    home.live.clear();
    home.recent.clear();
    home.recently_closed = 0;
    home.sessions.truncate(4);
    home.missions.truncate(4);
    for (i, s) in home.sessions.iter_mut().enumerate() {
        s.title = format!("Build {i}");
        s.state = SessionState::Working;
        s.started = i as u64;
        s.repository = Some("repo".into());
        s.summary = "Compiling.".into();
    }
    for (i, m) in home.missions.iter_mut().enumerate() {
        m.title = format!("Watch {i}");
        m.state = MissionState::Resting;
        m.next_check = Some(sample::NOW + 60 * (1 + i as u64));
        m.status = "Waiting.".into();
        m.summary = Default::default();
    }
    home
}

fn positions(screen: &mut Screen, which: Which) -> Vec<(String, u16, u16)> {
    screen
        .frame()
        .rows
        .iter()
        .filter(|r| r.which == which && r.region == Region::Tiles && r.nth == Some(0))
        .map(|r| (r.key.clone(), r.margins.left, r.y))
        .collect()
}

// [sessions.live] [missions.list] The brief or summary can be the same
// words that supplied the title. Keep the first distinct line of the brief.
#[test]
fn a_list_card_does_not_repeat_its_title_as_an_update() {
    let mut home = short_lists();
    home.sessions[0].summary = "Build 0".into();
    home.sessions[1].summary = "**Build 1**\nAll builds passed.".into();
    home.missions[0].status = "Watch 0".into();
    home.missions[0].brief = "Watch 0\nRead the test log.".into();
    home.missions[1].status = "Watch 1\nAll builds passed.".into();
    let mut screen = opened(home, true, 80, 48);
    for (key, title) in [("m1", "Watch 1"), ("s1", "Build 1")] {
        let report = super::updates::card_text(&mut screen, Region::Tiles, key);
        assert!(report.contains("All builds passed."), "{report}");
        assert_eq!(report.matches(title).count(), 1, "{report}");
    }
    for (key, title) in [("m0", "Watch 0"), ("s0", "Build 0")] {
        let text = super::updates::card_text(&mut screen, Region::Tiles, key);
        assert_eq!(text.matches(title).count(), 1, "{text}");
        if key == "m0" {
            assert!(text.contains("Read the test log."), "{text}");
        }
    }
}

// [sessions.count] [missions.list] Neither a state transition nor a
// replacement snapshot should move the card under the pointer.
#[test]
fn a_live_list_keeps_its_order_through_work_checks_and_reconnection() {
    for width in [40, 60, 80, 158, 240] {
        for which in [Which::Sessions, Which::Missions] {
            let mut home = short_lists();
            let mut screen = opened(home.clone(), true, width, 52);
            if width == 40 && which == Which::Missions {
                tap(&mut screen, "missions", 1000);
            }
            let before = positions(&mut screen, which);
            assert_eq!(before.len(), 4, "{width} {which:?}");
            let s = &mut home.sessions[3];
            s.state = SessionState::Done;
            s.turn_end = Some(TurnEnd::Landing);
            home.missions[3].state = MissionState::Working;
            home.missions[1].next_check = Some(sample::NOW + 3600);
            let delta = screen.home.change_to(&home).unwrap();
            screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(delta))), 2000);
            assert_eq!(positions(&mut screen, which), before, "{width} {which:?}");
            screen.missed_feed();
            home.sessions.reverse();
            home.missions.reverse();
            home.sessions[0].turn_end = Some(TurnEnd::Input);
            home.sessions[0].repository = Some("another".into());
            home.missions[0].state = MissionState::Resting;
            home.missions[0].next_check = Some(sample::NOW);
            home.version += 2;
            screen.daemon(all(home), 3000);
            assert_eq!(positions(&mut screen, which), before, "{width} {which:?}");
        }
    }
}

// [sessions.count] [missions.list] An arrival would sort first in a fresh
// window. In this one it joins at the end, even after a temporary request.
#[test]
fn new_work_joins_the_end_and_questions_take_priority() {
    let mut home = short_lists();
    let mut first = home.clone();
    first.sessions.remove(0);
    first.missions.remove(0);
    // The person can see the saved rows before the first live snapshot.
    let saved = Saved::new(Some(first), Default::default(), None);
    let mut screen = Screen::new(parts(), Some(saved), None);
    screen.clock(sample::NOW, 0);
    screen.resize(80, 48);
    let check = |screen: &mut Screen, ids: &[u8]| {
        for (which, prefix) in [(Which::Sessions, 's'), (Which::Missions, 'm')] {
            let shown = positions(screen, which).into_iter().map(|(id, _, _)| id);
            assert_eq!(
                shown.collect::<Vec<_>>(),
                ids.iter()
                    .map(|i| format!("{prefix}{i}"))
                    .collect::<Vec<_>>()
            );
        }
    };
    check(&mut screen, &[1, 2, 3]);
    home.version += 1;
    screen.daemon(all(home.clone()), 1000);
    check(&mut screen, &[1, 2, 3, 0]);
    home.sessions[0].state = SessionState::NeedsYou;
    home.missions[0].state = MissionState::NeedsYou;
    home.version += 1;
    screen.daemon(all(home.clone()), 2000);
    check(&mut screen, &[0, 1, 2, 3]);
    home.sessions[0].state = SessionState::Done;
    home.missions[0].state = MissionState::Working;
    home.version += 1;
    screen.daemon(all(home.clone()), 3000);
    check(&mut screen, &[1, 2, 3, 0]);
    check(&mut opened(home.clone(), true, 80, 48), &[0, 1, 2, 3]);

    // Replace two at once, keeping the count, and send the newer one first.
    for (index, number) in [(1, 4), (3, 5)] {
        home.sessions[index].id = format!("s{number}");
        home.missions[index].id = format!("m{number}");
    }
    home.sessions.reverse();
    home.missions.reverse();
    home.version += 1;
    screen.daemon(all(home), 4000);
    check(&mut screen, &[2, 0, 4, 5]);
}

// [screen.rows] [screen.widths] [screen.tap] A longer message must fit
// the card without moving a different session or the Missions heading.
#[test]
fn a_live_list_updates_short_and_long_text_in_place() {
    for (width, height) in [(40, 48), (60, 48), (80, 48), (158, 42), (240, 80)] {
        for which in [Which::Sessions, Which::Missions] {
            let mut home = short_lists();
            // Check growth from one line and shrinkage from a wrapped report.
            if width == 80 {
                let report = "Building dependencies. ".repeat(10);
                home.sessions[0].summary.clone_from(&report);
                home.missions[0].status = report;
            }
            let mut screen = opened(home.clone(), true, width, height);
            if width == 40 && which == Which::Missions {
                tap(&mut screen, "missions", 1000);
            }
            let before = positions(&mut screen, which);
            assert_eq!(before.len(), 4, "{width} {which:?}");
            let mid = screen.missions.area.start;
            for (i, update) in ["More work. ".repeat(12), "Ready.".into()]
                .into_iter()
                .enumerate()
            {
                home.sessions[0].summary.clone_from(&update);
                home.missions[0].status.clone_from(&update);
                home.version += 1;
                screen.daemon(all(home.clone()), 2000 + i as u64 * 1000);
                let words = super::updates::card_text(&mut screen, Region::Tiles, &before[0].0);
                assert!(
                    words.contains(update.split_whitespace().next().unwrap()),
                    "{width} {which:?} {words}"
                );
                assert_eq!(positions(&mut screen, which), before, "{width} {which:?}");
                assert_eq!(screen.missions.area.start, mid);
            }
            let (key, left, row) = &before[2];
            screen.input(
                Input::Tap {
                    col: left + 3,
                    row: *row,
                },
                3001,
            );
            screen.frame();
            let opened = if which == Which::Sessions {
                screen.reading_session()
            } else {
                screen.parts[which as usize].inspected()
            };
            assert_eq!(opened, Some(key.as_str()), "{width} {which:?}");
        }
    }
}

fn crowded() -> Home {
    let mut home = sample::many(35);
    home.needs.truncate(3);
    for n in 5..10 {
        let mut mission = home.missions[0].clone();
        mission.id = format!("extra-{n}");
        mission.title = format!("Build {n}");
        home.missions.push(mission);
    }
    home
}

fn visible(screen: &mut Screen, which: Which, prefix: &str) -> usize {
    screen
        .frame()
        .rows
        .iter()
        .filter(|r| r.which == which && r.region != Region::Side)
        .filter_map(|r| r.tap.as_ref()?.0.strip_prefix(prefix))
        .collect::<HashSet<_>>()
        .len()
}

// [screen.rows] [screen.widths] The terminal can report its icon support
// after the first frame. A client abbreviation takes more room than an icon.
#[test]
fn measuring_with_icons_uses_the_space_they_save() {
    for (width, height) in [(84, 40), (104, 39)] {
        let draw = |late| {
            let mut screen = opened(sample::busy(), true, width, height);
            if late {
                screen.frame();
            }
            screen.show_pictures(true);
            positions(&mut screen, Which::Sessions)
        };
        assert_eq!(draw(true), draw(false));
    }
}

// [screen.rows] [sessions.live] An unchanged redraw must keep the same
// activity, including on a tall card with space below the transcript.
#[test]
fn a_tall_card_keeps_the_same_activity_after_measurement() {
    let home = Day {
        home: 0,
        words: Vec::new(),
        counts: [1, 0, 0, 0],
    }
    .home(1);
    let mut screen = opened(home, false, 180, 60);
    let before = super::updates::card_text(&mut screen, Region::Tiles, "s0");
    assert!(before.contains("tests/upload.rs"), "{before}");
    screen.stale = true;
    assert_eq!(
        super::updates::card_text(&mut screen, Region::Tiles, "s0"),
        before
    );
}

// [screen.rows] [sessions.live] Keep space for the requested transcript,
// then give the unused rows back to missions.
#[test]
fn the_first_transcript_does_not_push_missions_down() {
    for (cols, rows, home) in [
        (156, 82, sample::busy()),
        (300, 95, sample::busy()),
        (360, 93, sample::many(40)),
    ] {
        let mut screen = opened(home, true, cols, rows);
        screen.frame();
        let id = screen
            .home
            .sessions
            .iter()
            .find(|s| s.title == "Check the backup job")
            .unwrap()
            .id
            .clone();
        let outside = screen.tiles.wall.find(&id).expect("room for Outside Rex");
        assert_eq!(outside.rows, crate::tiles::LOWEST);
        assert!(outside.is_tall());
        assert_eq!(
            screen.missions.area.start as usize,
            screen.tiles.body.start as usize + screen.tiles.wall.rows
        );
        let before = screen.missions.area.start;
        super::updates::say(&mut screen, &id, "Found a missing archive.", 2_000);
        let shown = super::updates::card_text(&mut screen, Region::Tiles, &id);
        assert!(shown.contains("Found a missing archive."), "{cols} {shown}");
        assert_eq!(screen.missions.area.start, before);
    }
}

// [screen.rows] [screen.tap] [screen.widths] The shorter neighbor used to end
// its background and its hit area a row before the next pair of cards.
#[test]
fn grids_meet_the_heading_and_cover_each_shelf() {
    let mut home = sample::packed();
    home.sessions.truncate(4);
    home.missions.truncate(4);
    for (i, s) in home.sessions.iter_mut().enumerate() {
        s.title = format!("Check {i}");
        s.summary = if i == 1 {
            "Check the new release on Linux and retry the Mac build."
        } else {
            "Ready."
        }
        .into();
        s.folder = "/repo".into();
        s.repository = Some("repo".into());
    }
    for (width, height) in [(80, 48), (158, 48), (219, 48), (245, 80)] {
        let mut screen = opened(home.clone(), true, width, height);
        screen.frame();
        for which in [Which::Sessions, Which::Missions] {
            let grid = screen.grid(which);
            let (a, b, next) = (
                &grid.wall.places[0],
                &grid.wall.places[1],
                &grid.wall.places[2],
            );
            let frame = &screen.frame;
            let head = frame
                .rows
                .iter()
                .filter(|r| r.which == which && r.region == Region::Tiles && r.key == HEAD)
                .map(|r| r.y)
                .max()
                .unwrap();
            assert_eq!(grid.body.start, head + 1, "{width} {which:?}");
            assert_eq!(a.top + a.rows, next.top);
            let edge = |key: &str| {
                frame
                    .rows
                    .iter()
                    .find(|r| r.which == which && r.region == Region::Tiles && r.key == key)
                    .unwrap()
                    .margins
            };
            let left = edge(&a.key);
            let right = edge(&b.key);
            assert_eq!(left.end(), right.from);
            for y in grid.body.start..grid.body.start + a.rows as u16 {
                for (x, key) in [
                    (left.from, &a.key),
                    (left.end() - 1, &a.key),
                    (right.from, &b.key),
                ] {
                    let hit = targets::hit(frame, x, y)
                        .unwrap_or_else(|| panic!("{width} ({x}, {y}) {key}"));
                    assert_eq!(&frame.rows[hit.row].key, key);
                }
            }
            if which == Which::Sessions {
                for (bg, fg) in [(18, 235), (250, 22)] {
                    let theme = Theme {
                        colors: Some(Colors {
                            ink: Rgb([fg; 3]),
                            paper: Rgb([bg; 3]),
                        }),
                        ..Theme::default()
                    };
                    let runs = Canvas::new(frame, height, &theme).grid.runs();
                    let paper = |x, y| {
                        runs.iter()
                            .find(|run| run.y == y && (run.x..run.x + run.width).contains(&x))
                            .unwrap()
                            .look
                            .paper
                    };
                    let ground = paper(left.left, grid.body.start);
                    assert!(ground.is_some());
                    for y in grid.body.start..grid.body.start + a.rows as u16 {
                        for x in [left.from, left.end() - 1, right.from, right.end() - 1] {
                            assert_eq!(paper(x, y), ground, "{width} ({x}, {y})");
                        }
                    }
                }
            }
        }
    }
}

// [screen.rows] Long lists use the same space as short lists, including
// after a wheel scroll moves the first visible card outside the first page.
#[test]
fn short_cards_meet_even_in_a_long_scrolling_grid() {
    let mut home = sample::many(400);
    for s in &mut home.sessions {
        s.title = "Build".into();
        s.state = SessionState::Done;
        s.turn_end = None;
        s.summary = "Tests passed.".into();
    }
    home.needs.clear();
    home.live.clear();
    home.recent.clear();
    let mut screen = opened(home, true, 158, 42);
    for i in [0, 180, 330, 22] {
        screen.frame();
        let place = &screen.tiles.wall.places[i];
        let key = place.key.clone();
        screen.tiles.scroll.offset = place.top;
        screen.tiles.scroll.free = true;
        screen.stale = true;
        screen.frame();
        let grid = &screen.tiles;
        let start = grid.scroll.offset;
        assert_eq!(grid.wall.find(&key).unwrap().top, start);
        let end = start + grid.body.len();
        for p in grid
            .wall
            .places
            .iter()
            .filter(|p| (start..end).contains(&p.top))
        {
            assert_eq!(p.rows, 2, "{p:?}");
        }
    }
    // Removing the first card in view must not make the next frame
    // measure the end of the list instead of the rows on screen.
    let mut next = screen.home.clone();
    let first = screen.tiles.wall.places[22].key.clone();
    next.sessions.retain(|s| s.id != first);
    next.version += 1;
    screen.daemon(all(next), 1200);
    let shown = screen.frame().clone();
    screen.stale = true;
    assert!(screen.frame() == &shown);
}

// [screen.rows] A full-width tile paints under the scroll indicator.
#[test]
fn scrolling_session_cards_keep_their_scroll_indicator() {
    let mut home = sample::many(85);
    for s in &mut home.sessions {
        s.state = SessionState::Working;
    }
    let mut screen = opened(home, true, 158, 37);
    screen.frame();
    let tiles = screen.grid(Which::Sessions);
    let frame = &screen.frame;
    let (x, rows) = frame
        .thumbs
        .iter()
        .find(|(x, rows)| *x == 157 && tiles.body.contains(&rows.start))
        .unwrap();
    let theme = Theme {
        colors: Some(Colors {
            ink: Rgb([235; 3]),
            paper: Rgb([18; 3]),
        }),
        ..Theme::default()
    };
    let runs = Canvas::new(frame, 37, &theme).grid.runs();
    let at = |x, y| {
        runs.iter()
            .find(|r| r.y == y && (r.x..r.x + r.width).contains(&x))
            .unwrap()
    };
    for y in rows.clone() {
        assert!(at(*x, y).text.ends_with('▕'), "at {x} {y}");
        assert_eq!(at(*x, y).look.paper, at(*x - 1, y).look.paper);
    }
}

fn target(screen: &mut Screen, tap: &str) -> (u16, u16) {
    screen
        .frame()
        .rows
        .iter()
        .find_map(|row| {
            let spot = row
                .spots
                .iter()
                .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == tap));
            let whole = row.tap.as_ref().is_some_and(|t| t.0 == tap);
            spot.map(|s| s.x)
                .or_else(|| whole.then_some(row.margins.left + 3))
                .map(|x| (x, row.y))
        })
        .unwrap_or_else(|| panic!("Missing {tap}"))
}

// [screen.rows] [screen.widths] [sessions.open]
#[test]
fn two_columns_give_missions_and_sessions_their_own_space() {
    let mut screen = opened(crowded(), true, 164, 48);
    let sessions = visible(&mut screen, Which::Sessions, "open ");
    let missions = visible(&mut screen, Which::Missions, "mission ");
    assert!(sessions >= 20, "{}", text(&mut screen));
    assert_eq!(missions, 10, "{}", text(&mut screen));
    for cols in [92, 120, 164, 218] {
        let mut screen = opened(crowded(), true, cols, 48);
        let (col, row) = target(&mut screen, "open s1");
        let (left, top) = target(&mut screen, "mission m0");
        assert!(col > screen.columns.main.end() && left > screen.columns.main.end() && top > row);
        let (first, across) = screen.columns.tiles.unwrap();
        assert!((0..across).any(|i| left == first.column(i).left + 3));
        screen.input(Input::Point { col, row }, 1000);
        assert!(!screen.frame().rows.iter().any(|r| r.region == Region::Side));
        assert_eq!(screen.reading_session(), None);
        screen.input(Input::Tap { col, row }, 2000);
        assert_eq!(screen.reading_session(), Some("s1"));
        assert_eq!(visible(&mut screen, Which::Sessions, "open "), 0);
        assert_eq!(visible(&mut screen, Which::Missions, "mission "), 0);
        press(&mut screen, Code::Esc, 3000);
        assert_eq!(target(&mut screen, "open s1"), (col, row));
        assert_eq!(screen.highlighted(), Some((Which::Sessions, "s1".into())));
    }
}

pub(super) fn tap(screen: &mut Screen, tap: &str, ms: u64) {
    let (col, row) = target(screen, tap);
    screen.input(Input::Tap { col, row }, ms);
    screen.frame();
}

// [missions.list] [screen.tap] [screen.widths]
#[test]
fn a_mission_opens_here_before_its_chat_and_keeps_its_place() {
    for cols in [40, 60, 80, 91, 92, 120, 164, 218, 219, 315] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        screen.input(Input::Paste("Draft".into()), 500);
        if cols == 40 {
            tap(&mut screen, "missions", 1000);
        }
        let at = target(&mut screen, "mission m0");
        tap(&mut screen, "mission m0", 2000);
        let shown = text(&mut screen);
        assert!(shown.contains("Open chat"), "{cols}\n{shown}");
        assert!(!screen.effects().iter().any(|e| matches!(
            e,
            Effect::Ask(_, HomeRequest::Open { .. } | HomeRequest::Mission { .. })
        )));
        if cols >= 92 {
            assert_eq!(screen.side.shown, Some((Which::Missions, "m0".into())));
            assert_eq!(
                visible(&mut screen, Which::Sessions, "open ") > 0,
                cols >= 219
            );
            if cols >= 219 {
                let (col, row) = target(&mut screen, "mission m1");
                screen.input(Input::Point { col, row }, 2100);
                screen.frame();
                assert_eq!(screen.side.shown, Some((Which::Missions, "m0".into())));
            } else {
                assert_eq!(visible(&mut screen, Which::Missions, "mission "), 0);
            }
            tap(&mut screen, "details m0", 3000);
        } else {
            press(&mut screen, Code::Esc, 3000);
        }
        assert_eq!(target(&mut screen, "mission m0"), at);
        assert_eq!(screen.highlighted(), Some((Which::Missions, "m0".into())));
        assert_eq!(draft(&screen), "Draft");
        assert!(!text(&mut screen).contains("Open chat"));
        press(&mut screen, Code::Enter, 4000);
        tap(&mut screen, "action open m0", 5000);
        assert!(screen.effects().iter().any(|e| matches!(e,
            Effect::Ask(_, HomeRequest::Open { session, .. }) if session == "m0")));
    }
}

// [missions.list] [queue.changed] [screen.tap] The request stays with its draft.
#[test]
fn mission_review_selects_the_displayed_request_without_answering() {
    for cols in [40, 60, 80, 158, 219] {
        let mut home = sample::busy();
        let m = &mut home.missions[0];
        m.state = vapor_proto::home::MissionState::NeedsYou;
        m.status = "The staging build passed.".into();
        let question = &mut home.needs[1];
        question.mission = Some(m.id.clone());
        question.text = "Publish this build?".into();
        let version = queue::key(question);
        let mut screen = opened(home, true, cols, 48);
        screen.input(Input::Paste("Keep this draft".into()), 500);
        if cols == 40 {
            tap(&mut screen, "missions", 1000);
        }
        tap(&mut screen, "mission m0", 2000);
        assert!(
            text(&mut screen).contains("The staging build passed."),
            "{cols}"
        );
        screen.effects();
        if cols == 80 {
            control(&mut screen, 'g', 3000);
        } else {
            tap(&mut screen, &format!("review {version}"), 3000);
        }
        let shown = text(&mut screen);
        assert_eq!(screen.focus, Which::Queue, "{cols}\n{shown}");
        let frame = screen.frame();
        assert!(
            frame.rows[frame.target().unwrap()]
                .key
                .starts_with(&version),
            "{cols}"
        );
        assert_eq!(draft(&screen), "Keep this draft");
        assert!(!screen.effects().iter().any(|e| matches!(
            e,
            Effect::Ask(_, HomeRequest::Answer { .. } | HomeRequest::Mission { .. })
        )));
    }
}

fn fold_button(screen: &mut Screen, which: Which, ms: u64) {
    let tap = if screen.folded(which) {
        sections::SHOW
    } else {
        sections::FOLD
    };
    let (col, row) = screen
        .frame()
        .rows
        .iter()
        .filter(|row| row.which == which)
        .find_map(|row| {
            row.spots
                .iter()
                .find(|spot| spot.tap.as_ref().is_some_and(|t| t.0 == tap))
                .map(|spot| (spot.x, row.y))
        })
        .unwrap_or_else(|| panic!("Missing {tap} for {which:?}\n{}", text(screen)));
    screen.input(Input::Tap { col, row }, ms);
    screen.frame();
}

fn control(screen: &mut Screen, letter: char, ms: u64) {
    screen.input(
        Input::Key(Key {
            ctrl: true,
            ..Key::plain(Code::Char(letter))
        }),
        ms,
    );
    screen.frame();
}

// [screen.rows] [screen.tap] [screen.guard]
#[test]
fn folded_lists_keep_their_heading_and_do_not_act_on_hidden_rows() {
    let mut screen = opened(sample::busy(), true, 80, 60);
    let mut ms = 0;
    for which in [Which::Usage, Which::Missions, Which::Sessions, Which::Queue] {
        fold_button(&mut screen, which, ms + 1000);
        assert!(screen.folded(which), "{which:?}");
        let mut rows = screen
            .frame()
            .rows
            .iter()
            .filter(|row| row.which == which && !row.key.is_empty());
        assert_eq!(rows.next().unwrap().key, HEAD);
        assert!(rows.next().is_none());
        ms += 2000;
        fold_button(&mut screen, which, ms);
        assert!(!screen.folded(which));
        assert!(
            screen
                .frame()
                .rows
                .iter()
                .any(|r| r.which == which && !r.key.is_empty() && r.key != HEAD)
        );
    }
    press(&mut screen, Code::Down, ms + 1000);
    assert_eq!(screen.focus, Which::Queue);
    control(&mut screen, 'l', ms + 2000);
    assert!(screen.folded(Which::Queue));
    let effects = press(&mut screen, Code::Enter, ms + 3000);
    assert!(!screen.folded(Which::Queue));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(press(&mut screen, Code::Enter, ms + 3001).is_empty());
}

// [screen.rows] [screen.widths] [sessions.open]
#[test]
fn folds_apply_only_in_the_stack_and_search_reveals_sessions() {
    let mut screen = opened(sample::busy(), true, 80, 50);
    fold_button(&mut screen, Which::Sessions, 1000);
    assert!(screen.folded(Which::Sessions));
    for cols in [164, 219, 40] {
        screen.resize(cols, 50);
        assert!(visible(&mut screen, Which::Sessions, "open ") > 0, "{cols}");
        assert!(!screen.folded(Which::Sessions));
    }
    screen.resize(80, 50);
    assert_eq!(visible(&mut screen, Which::Sessions, "open "), 0);
    control(&mut screen, 'f', 2000);
    assert_eq!(screen.focus, Which::Sessions);
    assert!(!screen.folded(Which::Sessions));
    assert!(screen.parts[Which::Sessions as usize].open());
}

// [screen.widths] [sessions.open] [screen.guard]
#[test]
fn grid_navigation_survives_a_resize_during_a_reply() {
    for cols in [92, 164, 219] {
        let mut screen = opened(crowded(), true, cols, 32);
        assert!(text(&mut screen).contains("→ sessions"));
        press(&mut screen, Code::Right, 1000);
        assert_eq!(screen.focus, Which::Sessions);
        press(&mut screen, Code::Left, 1500);
        assert_eq!(screen.focus, Which::Prompt);
        tap(&mut screen, &crate::picker::Hit::Sessions.tap(), 2000);
        assert_eq!(screen.focus, Which::Sessions);
        press(&mut screen, Code::PageDown, 2500);
        let (_, id) = screen.highlighted().unwrap();
        let before = target(&mut screen, &format!("open {id}"));
        press(&mut screen, Code::Enter, 3000);
        assert_eq!(screen.reading_session(), Some(id.as_str()));
        press(&mut screen, Code::Esc, 3500);
        assert_eq!(target(&mut screen, &format!("open {id}")), before);
        press(&mut screen, Code::Enter, 4000);
        screen.input(Input::Paste("Save for later".into()), 4500);
        for width in [80, 219, 164, cols] {
            screen.resize(width, 32);
            assert!(
                text(&mut screen).contains("Save for later"),
                "{cols} to {width}"
            );
            assert_eq!(screen.reading_session(), Some(id.as_str()));
        }
        press(&mut screen, Code::Esc, 5000);
        assert_eq!(screen.highlighted(), Some((Which::Sessions, id)));
    }
}

// [screen.tap] [missions.list] [screen.guard]
#[test]
fn a_mission_that_disappears_cannot_open_its_neighbour() {
    let mut home = sample::busy();
    let mut screen = opened(home.clone(), true, 164, 48);
    let (col, row) = target(&mut screen, "mission m0");
    home.missions.retain(|m| m.id != "m0");
    home.version += 1;
    screen.daemon(all(home), 2100);
    screen.prepare();
    screen.shown(2110);
    screen.input_at(Input::Tap { col, row }, 2200, 2000);
    screen.frame();
    assert!(screen.inspected().is_none());
    assert!(screen.columns.tiles.is_some());
    assert!(!screen.effects().iter().any(|e| matches!(
        e,
        Effect::Ask(_, HomeRequest::Open { .. } | HomeRequest::Mission { .. })
    )));
}

// [missions.list] [screen.tap] [screen.guard]
#[test]
fn leaving_a_mission_disarms_its_chat_and_actions() {
    for cols in [80, 164, 219] {
        let mut home = sample::busy();
        home.missions.truncate(1);
        home.needs.clear();
        let mut screen = opened(home, true, cols, 48);
        tap(&mut screen, "mission m0", 1000);
        press(&mut screen, Code::Right, 1500);
        assert!(text(&mut screen).contains("Open chat"));
        press(&mut screen, Code::Char('x'), 2000);
        assert_eq!(screen.focus, Which::Prompt);
        assert!(!text(&mut screen).contains("Open chat"), "{cols}");
        tap(&mut screen, "mission m0", 3000);
        assert!(text(&mut screen).contains("Open chat"));
        if cols >= 92 {
            control(&mut screen, 'f', 4000);
            assert_eq!(screen.focus, Which::Sessions);
            assert!(!text(&mut screen).contains("Open chat"));
        }
        assert_eq!(draft(&screen), "x");
    }
}

// [sessions.open] [screen.rows] [screen.widths]
#[test]
fn back_from_a_tile_reveals_the_session_in_a_narrower_list() {
    for click in [false, true] {
        let mut screen = opened(sample::busy(), true, 80, 60);
        fold_button(&mut screen, Which::Sessions, 1000);
        screen.resize(164, 48);
        screen.frame();
        if click {
            tap(&mut screen, "open s1", 3000);
        } else {
            press(&mut screen, Code::Right, 2000);
            press(&mut screen, Code::Enter, 3000);
        }
        let id = screen.reading_session().unwrap().to_owned();
        screen.resize(80, 60);
        press(&mut screen, Code::Esc, 4000);
        assert_eq!(screen.highlighted(), Some((Which::Sessions, id)));
    }
}

// [missions.list] [screen.widths]
#[test]
fn page_keys_read_the_selected_mission_even_in_the_full_list() {
    for cols in [80, 92, 164, 219] {
        let mut home = sample::busy();
        home.missions[0].waiting = (0..80).map(|i| format!("Worker {i}")).collect();
        let mut screen = opened(home, true, cols, 48);
        if cols >= 92 {
            tap(&mut screen, "archived", 1000);
            // Showing the archive scrolls to the most recent archived card.
            press(&mut screen, Code::Home, 1500);
        }
        tap(&mut screen, "mission m0", 2000);
        press(&mut screen, Code::PageDown, 3000);
        assert_eq!(screen.inspected(), Some((Which::Missions, "m0".into())));
        assert!(screen.side.scroll.offset > 0);
        press(&mut screen, Code::PageUp, 4000);
        assert_eq!(screen.side.scroll.offset, 0);

        // The wheel can hide the chosen action. Enter must leave it alone
        // until an arrow brings it back into view.
        let col = screen.columns.conversation().left;
        screen.input(
            Input::Wheel {
                by: 12,
                col,
                row: 4,
            },
            5000,
        );
        assert!(screen.frame().target().is_none(), "{cols}");
        assert!(press(&mut screen, Code::Enter, 6000).is_empty(), "{cols}");
        press(&mut screen, Code::Up, 7000);
        let open = target(&mut screen, "action open m0").1;
        let frame = screen.frame();
        assert_eq!(frame.rows[frame.target().unwrap()].y, open, "{cols}");
    }
}

// [screen.rows] [sessions.live] A wheel scroll takes a live card offscreen.
// When the delayed request drops that update, keep the next title in view.
#[test]
fn dropping_a_live_row_above_the_view_preserves_the_scrolled_card() {
    use vapor_proto::home::{Live, Now, PullState};
    let mut home = sample::busy();
    home.needs.clear();
    home.missions.clear();
    home.live.clear();
    home.recent.clear();
    home.sessions = (0..7)
        .map(|i| {
            let mut session = home.sessions[0].clone();
            session.id = format!("row-{i}");
            session.title = format!("Title {i}");
            session.state = SessionState::Done;
            session.summary = "One line".into();
            home.live.push(Now {
                id: session.id.clone(),
                live: vec![Live::Pull {
                    repo: None,
                    number: 81,
                    state: PullState::Ready,
                    passed: 2,
                    checks: 2,
                }],
            });
            session
        })
        .collect();
    let mut screen = opened(home, true, 40, 19);
    screen.frame();
    let first = screen.tiles.wall.places[0].clone();
    let second = screen.tiles.wall.places[1].clone();
    assert_eq!(first.rows, 3);
    assert!(screen.tiles.body.len() + second.top < screen.tiles.wall.rows);
    screen.tiles.scroll.free = true;
    screen.tiles.scroll.offset = second.top;
    screen.stale = true;
    screen.frame();
    let before = screen.tiles.scroll.offset;
    assert_eq!(before, second.top);
    screen.settle(1200);
    screen.frame();
    assert!(screen.home.live(&first.key).is_empty());
    let visible = screen.tiles.wall.find(&second.key).unwrap();
    assert_eq!(screen.tiles.scroll.offset, visible.top);
}

// [screen.widths] [screen.rows] [missions.list] [sessions.live]
#[test]
fn both_grids_keep_two_lines_and_scroll_separately() {
    for width in [60, 80, 92, 164, 219, 260] {
        let mut home = crowded();
        for n in 10..60 {
            let mut mission = home.missions[0].clone();
            mission.id = format!("extra-{n}");
            mission.title = format!("Build {n}");
            home.missions.push(mission);
        }
        let mut screen = opened(home, true, width, 36);
        let start = |screen: &mut Screen, which| {
            let grid: Vec<_> = screen
                .frame()
                .rows
                .iter()
                .filter(|r| {
                    r.which == which
                        && r.region == Region::Tiles
                        && r.form == Form::Row
                        && r.tap.is_some()
                })
                .collect();
            assert!(grid.len() >= 2, "{width} {which:?}");
            let pair = grid
                .windows(2)
                // The top can cut through the continuation of a wrapped
                // card. Compare the first title and its own next line.
                .find(|pair| pair[0].nth == Some(0) && pair[0].key == pair[1].key)
                .unwrap_or_else(|| panic!("no complete card at {width} {which:?}"));
            let first = pair[0];
            assert_eq!(pair[1].y, first.y + 1);
            assert!(!pair[1].spots.is_empty(), "{width} {which:?}");
            if matches!(width, 80 | 164 | 219 | 260) {
                assert!(
                    grid.iter()
                        .any(|r| r.y == first.y && r.margins.left > first.margins.left),
                    "{width} {which:?}"
                );
            }
            (first.key.clone(), first.margins.left, first.y)
        };
        let sessions = start(&mut screen, Which::Sessions);
        let missions = start(&mut screen, Which::Missions);
        assert_eq!(sessions.1, missions.1);
        assert!(sessions.2 < missions.2);
        assert_eq!(missions.1 > screen.columns.main.end(), width >= 92);
        let wheel = |screen: &mut Screen, col: u16, row: u16, ms: u64| {
            let mut inputs = Vec::new();
            let bytes = format!("\x1b[<65;{};{}M", col + 1, row + 1);
            crate::keys::Parser::default().feed(bytes.as_bytes(), &mut inputs);
            for by in 0..4 {
                screen.input(inputs[0].clone(), ms + by);
                screen.frame();
            }
        };
        wheel(&mut screen, missions.1, missions.2, 1000);
        assert_eq!(sessions, start(&mut screen, Which::Sessions));
        let scrolled = start(&mut screen, Which::Missions);
        assert_ne!(missions.0, scrolled.0);
        wheel(&mut screen, sessions.1, sessions.2, 2000);
        assert_eq!(scrolled, start(&mut screen, Which::Missions));
        assert_ne!(sessions.0, start(&mut screen, Which::Sessions).0);
    }
}

// [usage.line] [screen.rows] [screen.tap]
#[test]
fn the_chart_and_daily_total_open_logins_and_escape_restores_both_grids() {
    for (width, rows) in [(54, 24), (80, 32), (92, 24)] {
        let mut home = sample::busy();
        home.usage.rates = Some(
            [vapor_proto::home::TokenRate {
                tokens: 12_000,
                trend: None,
            }; 3],
        );
        let mut screen = opened(home, true, width, rows);
        let shown = text(&mut screen);
        assert!(
            shown.contains("tok/day") && !shown.contains("Login "),
            "{shown}"
        );
        // From 92 columns on, sessions and missions have columns of their own.
        let whole = rows >= 28 || width >= 92;
        assert_eq!(shown.contains("tok/hr"), whole, "{shown}");
        let positions = |s: &mut Screen| [target(s, "open s1"), target(s, "mission m0")];
        let before = positions(&mut screen);
        tap(&mut screen, usage::COMPACT, 1000);
        assert!(screen.parts[Which::Usage as usize].open(), "{width}");
        assert!(text(&mut screen).contains("Login "), "{width}");
        press(&mut screen, Code::Esc, 2000);
        assert!(screen.compact_usage());
        assert_eq!(positions(&mut screen), before);
        press(&mut screen, Code::Enter, 3000);
        assert!(screen.parts[Which::Usage as usize].open(), "{width}");
    }
}

/// The rows of the closed Usage under its heading. The chart and the rates in them must leave
/// these lists as they are without them.
fn usage_rows(mut home: Home, (width, rows): (u16, u16), lists: &[Which]) -> usize {
    home.usage.rates = Some(
        [vapor_proto::home::TokenRate {
            tokens: 12_000,
            trend: None,
        }; 3],
    );
    let keys = |screen: &mut Screen, which: Which| {
        let rows = screen.frame().rows.iter();
        let keys = rows.filter(|row| row.which == which && !row.key.is_empty());
        keys.map(|row| row.key.clone()).collect::<Vec<_>>()
    };
    let mut screen = opened(home.clone(), true, width, rows);
    assert!(screen.compact_usage());
    // Without a curve and rates, it has one row.
    (home.usage.curve, home.usage.rates) = (None, None);
    let mut without = opened(home, true, width, rows);
    for &which in lists {
        let (shown, all) = (keys(&mut screen, which), keys(&mut without, which));
        assert_eq!(shown, all, "{width}x{rows} {which:?}");
    }
    // They make no column scroll.
    let pages = [&mut screen, &mut without].map(|screen| screen.frame().pages.is_some());
    assert_eq!(pages[0], pages[1], "{width}x{rows}");
    let usage = keys(&mut screen, Which::Usage);
    usage.iter().filter(|key| *key == usage::COMPACT).count()
}

// [usage.line] [screen.rows]
#[test]
fn beside_the_session_columns_the_closed_chart_takes_only_rows_that_the_queue_leaves() {
    for width in [92, 104, 156] {
        let heights = (9..28).map(|rows| {
            let size = (width, rows);
            usage_rows(sample::busy(), size, &[Which::Queue])
        });
        let heights: Vec<_> = heights.collect();
        assert!(heights.is_sorted(), "{width} {heights:?}");
        let ends = (heights.first(), heights.last());
        assert_eq!(ends, (Some(&0), Some(&3)), "{width} {heights:?}");
        // With one or two rows to spare, it has those.
        let has = |rows| heights.contains(&rows);
        assert!(has(1) && has(2), "{width} {heights:?}");
    }
}

// [usage.line] [screen.rows]
#[test]
fn in_one_column_the_curve_has_a_row_of_every_low_pane() {
    let lists = [Which::Queue, Which::Sessions, Which::Missions];
    for home in [sample::quiet(), sample::busy()] {
        for width in [27, 31, 36, 44, 54, 80, 91] {
            // A narrow pane with less rows shows one list at a time.
            let low = if width <= 50 { 24 } else { 12 };
            for rows in low..28 {
                let size = (width, rows);
                assert_eq!(usage_rows(home.clone(), size, &lists), 1, "{size:?}");
                let mut screen = opened(home.clone(), true, width, rows);
                let frame = screen.frame().rows.iter();
                let row = frame.filter(|row| row.key == usage::COMPACT);
                let spots = row.flat_map(|row| &row.spots);
                let curves = spots.filter(|spot| matches!(spot.what, What::Curve(_)));
                assert_eq!(curves.count(), 1, "{size:?}");
            }
        }
    }
}

/// The panel as a person opens it, if it has a chart or more logins than the short list shows.
fn with_logins(home: &Home, (width, rows): (u16, u16)) -> Option<Screen> {
    let mut screen = opened(home.clone(), true, width, rows);
    // The heading does the same as the row with the rest, but its first cells fold the panel.
    let place = screen.frame().rows.iter().rev().find_map(|row| {
        let opens = |tap: &Tap| [usage::COMPACT, "more"].contains(&tap.0.as_str());
        let here = row.which == Which::Usage && row.tap.as_ref().is_some_and(opens);
        here.then_some((row.margins.left + 8, row.y))
    });
    let (col, row) = place?;
    screen.input(Input::Tap { col, row }, 1000);
    screen.frame();
    // On a phone they have a page of their own.
    let opens = screen.parts[Which::Usage as usize].open() || screen.tab == Some(Which::Usage);
    assert!(opens, "{width}x{rows}\n{}", text(&mut screen));
    Some(screen)
}

// [usage.line] [usage.login]
#[test]
fn the_curve_makes_no_opened_list_of_logins_scroll() {
    let sizes = [54, 73, 92, 100, 120, 177, 219]
        .into_iter()
        .flat_map(|width| {
            let rows = [12, 14, 16, 18, 20, 22, 24, 26, 30, 36];
            rows.map(|rows| (width, rows))
        });
    let mut all_in_view = 0;
    for (size, home) in sizes.flat_map(|size| [(size, sample::quiet()), (size, sample::nine())]) {
        let mut without = home.clone();
        without.usage.curve = None;
        let Some(mut without) = with_logins(&without, size) else {
            continue;
        };
        if without.frame().pages.is_some() {
            continue;
        }
        let mut screen = with_logins(&home, size).unwrap();
        let shown = text(&mut screen);
        assert!(screen.frame().pages.is_none(), "{size:?}\n{shown}");
        for row in ["Add a login", "Settings"] {
            assert!(shown.contains(row), "{size:?} {row}\n{shown}");
        }
        let logins = |screen: &mut Screen| visible(screen, Which::Usage, "login ");
        assert_eq!(
            logins(&mut screen),
            logins(&mut without),
            "{size:?}\n{shown}"
        );
        all_in_view += 1;
    }
    assert!(all_in_view > 50, "{all_in_view}");
    // These have a row for everything, and only the first has none for the curve.
    for (home, size, has_curve) in [
        (sample::quiet(), (100, 16), false),
        (sample::quiet(), (92, 24), true),
        (sample::nine(), (73, 20), true),
    ] {
        let mut screen = with_logins(&home, size).unwrap();
        let shown = text(&mut screen);
        assert!(screen.frame().pages.is_none(), "{size:?}\n{shown}");
        assert_eq!(has_a_curve(&mut screen), has_curve, "{size:?}\n{shown}");
    }
}

fn has_a_curve(screen: &mut Screen) -> bool {
    let rows = screen.frame().rows.iter();
    let mut usage = rows.filter(|row| row.which == Which::Usage);
    usage.any(|row| {
        row.spots
            .iter()
            .any(|spot| matches!(spot.what, What::Curve(_)))
    })
}

// [usage.line]
#[test]
fn an_opened_list_that_is_too_long_begins_with_the_curve() {
    for size in [(54, 12), (80, 12), (100, 12)] {
        let mut screen = with_logins(&sample::nine(), size).unwrap();
        let shown = text(&mut screen);
        let frame = screen.frame();
        assert!(frame.pages.is_some(), "{size:?}\n{shown}");
        assert!(has_a_curve(&mut screen), "{size:?}\n{shown}");
    }
}

// [screen.rows] [prompt.choice]
#[test]
fn every_list_stays_in_view_under_the_board_of_models() {
    for (home, size) in [
        (sample::evening(), (120, 42)),
        (sample::evening(), (120, 43)),
        (sample::evening(), (177, 39)),
        (sample::evening(), (219, 42)),
        (sample::busy(), (177, 42)),
    ] {
        let mut screen = opened(home, true, size.0, size.1);
        press(&mut screen, Code::Tab, 1000);
        assert!(screen.board);
        let shown = text(&mut screen);
        assert!(screen.frame().pages.is_none(), "{size:?}\n{shown}");
    }
    // A low window has no empty rows between its parts. The chart gets that one, too.
    let mut screen = opened(sample::busy(), true, 100, 26);
    press(&mut screen, Code::Tab, 1000);
    assert!(screen.board && screen.compact_usage());
    let rows = screen.frame().rows.iter();
    let chart = rows.filter(|row| row.which == Which::Usage && row.key == usage::COMPACT);
    assert_eq!(chart.count(), 2, "{}", text(&mut screen));
}

// [screen.widths] [screen.guard]
#[test]
fn the_selected_grid_has_room_in_a_short_pane() {
    for width in [51, 60, 80] {
        let mut screen = opened(sample::busy(), true, width, 12);
        for n in 1..=8 {
            press(&mut screen, Code::Down, n * 1000);
            if screen.focus == Which::Sessions {
                break;
            }
        }
        assert_eq!(screen.focus, Which::Sessions);
        assert!(screen.frame().target().is_some(), "{}", text(&mut screen));
        assert!(text(&mut screen).contains("4 need you"));
        press(&mut screen, Code::End, 10000);
        press(&mut screen, Code::Down, 11000);
        assert_eq!(screen.focus, Which::Missions);
        assert_eq!(screen.highlighted(), Some((Which::Missions, "m0".into())));
    }
}

// [screen.rows] [screen.guard]
#[test]
fn a_long_request_leaves_the_closed_sessions_control_reachable() {
    let home = Day {
        home: 0,
        words: vec![(4, 9), (1, 1), (0, 1), (0, 1)],
        counts: [0, 3, 0, 0],
    }
    .home(2);
    let mut screen = opened(home, false, 80, 24);
    press(&mut screen, Code::Down, 1_000);
    screen.input(
        Input::Key(Key {
            shift: true,
            ..Key::plain(Code::Char('/'))
        }),
        2_000,
    );
    let shown = text(&mut screen);
    assert_eq!(screen.focus, Which::Sessions, "{shown}");
    assert!(screen.frame().target().is_some(), "{shown}");
}

// [missions.list] [screen.tap]
#[test]
fn tapping_the_archive_count_reveals_the_selected_card_immediately() {
    for width in [80, 92, 219] {
        for hit in ["archived", "count"] {
            let mut screen = opened(crowded(), true, width, 27);
            tap(&mut screen, hit, 1000);
            assert_eq!(screen.highlighted(), Some((Which::Missions, "m5".into())));
            target(&mut screen, "mission m5");
        }
    }
}

// [screen.widths] [missions.list]
#[test]
fn down_follows_the_mission_reader_width_before_reaching_workers() {
    for cols in [40, 80, 92, 164, 219] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        tap(&mut screen, "mission m0", 1000);
        let open = target(&mut screen, "action open m0").1;
        let archive = target(&mut screen, "action archive m0").1;
        let wrapped = archive > open;
        assert_eq!(wrapped, matches!(cols, 40 | 92), "{cols}");
        press(&mut screen, Code::Down, 2000);
        if wrapped {
            let frame = screen.frame();
            assert_eq!(frame.rows[frame.target().unwrap()].y, archive, "{cols}");
            press(&mut screen, Code::Down, 3000);
        }
        let frame = screen.frame();
        let worker = &frame.rows[frame.target().unwrap()];
        assert_eq!(worker.tap, Some(Tap("open m0-w0".into())), "{cols}");
    }
}

// [missions.list] [screen.widths]
#[test]
fn opening_the_same_mission_again_shows_its_actions_after_paging() {
    let mut screen = opened(sample::busy(), true, 219, 16);
    tap(&mut screen, "mission m0", 1000);
    target(&mut screen, "action open m0");
    press(&mut screen, Code::PageDown, 2000);
    assert!(screen.side.scroll.offset > 0);
    press(&mut screen, Code::Esc, 3000);
    press(&mut screen, Code::Enter, 4000);
    target(&mut screen, "action open m0");
}

// [usage.line] [screen.widths] [screen.tap]
#[test]
fn one_escape_returns_from_the_phone_chart_to_both_grids() {
    let mut screen = opened(sample::busy(), true, 40, 30);
    tap(&mut screen, usage::COMPACT, 1000);
    assert!(text(&mut screen).contains("Login "));
    press(&mut screen, Code::Esc, 2000);
    assert_eq!(screen.focus, Which::Prompt);
    assert!(screen.compact_usage());
    target(&mut screen, "open s1");
    target(&mut screen, "mission m0");
}
