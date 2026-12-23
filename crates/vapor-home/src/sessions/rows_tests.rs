// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::tests::{cx, text};
use super::*;
use crate::sample::{busy, rough};
use crate::view::{From, Part, Then};
use proptest::prelude::*;
use vapor_proto::home::{HomeRequest, Place, SessionState};

/// A pane in which the closed list may take this many rows.
fn with(room: u16) -> Cx {
    Cx {
        room: Some(room),
        ..cx(75)
    }
}

fn draw(part: &Sessions, home: &Home, room: u16) -> String {
    text(&part.lines(home, &with(room)))
}

fn press(part: &mut Sessions, home: &Home, room: u16, code: Code) -> Did {
    part.key(Key::plain(code), home, &with(room))
}

fn opens(id: &str) -> Did {
    Did::And(Then::Ask(HomeRequest::Open {
        session: id.into(),
        from: None,
    }))
}

#[test]
fn the_sessions_stand_under_their_count() {
    let home = busy();
    let part = Sessions::default();
    let list = draw(&part, &home, 34);
    let first = ">9 working / 3 done  Find   Rex order

 Vapor
 ● Fix the flaky upload test  Opus high         2m
   Found the race: the retry starts before the lock is released.
 ◆ Rotate the signing keys  Sol high          4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
";
    let last = "
 site
 ○ Fix the pricing table on phones  Sonnet high       2h
   The columns wrap below 400 pixels.

 Outside Rex  1
 Closed  2";
    assert!(list.starts_with(first) && list.ends_with(last), "{list}");
    // By the last update there are no groups, so each row names its own.
    let by_time = Sessions {
        by_time: true,
        ..Sessions::default()
    };
    let list = draw(&by_time, &home, 34);
    let first = ">9 working / 3 done  Find   Last updated

 ◆ Compare the two map libraries  Vapor   Neon high         1m
";
    assert!(list.starts_with(first), "{list}");

    // Without a session in Rex, those outside aren't only named.
    let mut home = busy();
    home.sessions.retain(|s| s.place == Place::Elsewhere);
    assert_eq!(
        draw(&part, &home, 34),
        ">1 outside Rex  Find   Rex order

 Outside Rex  1
 ● Check the backup job  Opus medium       9m
   Reads last night's log."
    );
}

#[test]
fn a_long_title_goes_on_where_nothing_else_stands() {
    let mut home = busy();
    home.sessions.truncate(1);
    let session = &mut home.sessions[0];
    session.summary.clear();
    session.title =
        "Find out why the nightly export of the customer list stops after an hour".into();
    let list = draw(&Sessions::default(), &home, 10);
    let rows = "
 ● Find out why the nightly export of the customer  Opus high         2m
   list stops after an hour";
    assert!(list.ends_with(rows), "{list}");
}

#[test]
fn with_less_room_a_session_loses_its_second_row_and_then_its_heading() {
    let mut home = busy();
    let part = Sessions::default();
    let rows = |home: &Home, room| part.lines(home, &with(room)).len();
    for (room, takes) in [
        (60, 34),
        (34, 34),
        // The sessions that nobody works with go first.
        (33, 31),
        (31, 31),
        // Without the empty rows.
        (30, 30),
        (28, 28),
        // One row for each session.
        (27, 22),
        (19, 19),
        (18, 18),
        (16, 16),
        // Without the names of the groups.
        (15, 13),
        (13, 13),
        // Some are out of view.
        (12, 12),
        (4, 4),
        // The count says more than two sessions do.
        (3, 1),
        (0, 1),
    ] {
        assert_eq!(rows(&home, room), takes, "{room}");
    }
    // What the sessions say never moves anything.
    for session in &mut home.sessions {
        session.summary.clear();
    }
    assert_eq!(rows(&home, 34), 34);
    home.sessions.clear();
    assert_eq!(rows(&home, 34), 0);
}

#[test]
fn sessions_out_of_view_come_with_the_highlight() {
    let home = busy();
    let mut part = Sessions::default();
    let mut page = |downs: usize| {
        for _ in 0..downs {
            assert_eq!(press(&mut part, &home, 6, Code::Down), Did::Done);
        }
        let list = draw(&part, &home, 6);
        let rows: Vec<_> = list.lines().map(str::to_owned).collect();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows.iter().filter(|row| row.starts_with('>')).count(), 1);
        (rows[0].clone(), rows[1].clone())
    };
    let is = |count: &str, first: &str| (count.to_owned(), first.to_owned());
    assert_eq!(
        page(0),
        is(
            ">9 working / 3 done, 7 more below  Find   Rex order",
            " ● Fix the flaky upload test  Opus high         2m",
        )
    );
    // Nothing moves until the highlight has to.
    let (_, first) = page(5);
    assert_eq!(first, " ● Fix the flaky upload test  Opus high         2m");
    assert_eq!(
        page(1),
        is(
            " 9 working / 3 done, 5 above, 2 below  Find   Rex order",
            ">○ Draft the 2.4 release notes  Sonnet high      14m",
        )
    );
    let (count, _) = page(6);
    assert_eq!(count, " 9 working / 3 done, 7 more above  Find   Rex order");
    assert_eq!(press(&mut part, &home, 6, Code::Down), Did::Pass);
}

#[test]
fn the_highlight_goes_through_the_sessions_and_on_to_the_next_part() {
    let home = busy();
    let mut part = Sessions::default();
    part.enter(From::Above, &home, &with(40));
    assert_eq!(part.at, Item::Count);
    assert_eq!(press(&mut part, &home, 40, Code::Up), Did::Pass);
    // Letters are for the prompt.
    for code in [Code::Char('l'), Code::Backspace, Code::Left, Code::Esc] {
        assert_eq!(press(&mut part, &home, 40, code), Did::Pass);
    }
    press(&mut part, &home, 40, Code::Down);
    press(&mut part, &home, 40, Code::Down);
    assert_eq!(press(&mut part, &home, 40, Code::Enter), opens("s1"));

    part.enter(From::Below, &home, &with(40));
    assert_eq!(part.at, Item::Head("closed".into()));
    assert_eq!(press(&mut part, &home, 40, Code::Down), Did::Pass);
    press(&mut part, &home, 40, Code::Up);
    press(&mut part, &home, 40, Code::Up);
    assert_eq!(part.at, Item::Session("s11".into()));
    // The search starts from there.
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    part.key(find, &home, &with(40));
    assert!(part.open());
    assert_eq!(part.at, Item::Session("s11".into()));
}

#[test]
fn the_count_opens_the_list_and_a_group_opens_alone() {
    let home = busy();
    let all = "9 working / 3 done";
    let (outside, closed) = ("1 outside Rex", "2 closed");
    for (item, tap, count) in [
        (Item::Count, "list", all),
        (Item::Head("outside".into()), "head outside", outside),
        (Item::Head("closed".into()), "head closed", closed),
    ] {
        let mut part = Sessions::default();
        let lines = part.lines(&home, &with(40));
        let tapped = lines.iter().filter_map(|line| line.tap.as_ref());
        let tapped = tapped.filter(|line| line.0 == tap).count();
        assert_eq!(tapped, 1, "{tap}");
        part.tap(&Tap(tap.into()), &home, &with(40));
        let mut pressed = Sessions {
            at: item,
            ..Sessions::default()
        };
        press(&mut pressed, &home, 40, Code::Enter);
        for part in [part, pressed] {
            assert!(part.open());
            assert_eq!(part.headline(&home), count);
            assert!(matches!(part.at, Item::Session(_)));
        }
    }
    // A tap on either row of a session opens its pane.
    let mut part = Sessions::default();
    let lines = part.lines(&home, &with(40));
    let rows = lines.iter().filter(|line| line.key == "s5");
    let taps: Vec<_> = rows.filter_map(|line| line.tap.clone()).collect();
    assert_eq!(taps.len(), 2);
    for tap in &taps {
        assert_eq!(part.tap(tap, &home, &with(40)), opens("s5"));
    }
    assert!(!part.open());
}

#[test]
fn the_highlight_stays_at_its_place_when_a_session_ends() {
    let mut home = busy();
    let mut part = Sessions::default();
    press(&mut part, &home, 40, Code::Down);
    press(&mut part, &home, 40, Code::Down);
    home.sessions[1].state = SessionState::Closed;
    home.sessions[1].place = Place::Nowhere;
    part.changed(&home, &with(40));
    assert_eq!(part.at, Item::Session("s2".into()));
    // The pane became small, so there is only the count.
    assert_eq!(text(&part.lines(&home, &cx(75))), ">8 working / 3 done");
}

#[test]
fn it_asks_for_the_closed_sessions_while_it_names_them() {
    let home = busy();
    let mut part = Sessions::default();
    assert_eq!(part.wants(&home, &cx(75)), None);
    assert!(part.wants(&home, &with(40)).is_some());
    assert_eq!(part.wants(&home, &with(40)), None);
}

proptest! {
    /// The parts below never move because of what a session says, and the highlight is always
    /// on a row that is shown.
    #[test]
    fn it_keeps_to_its_rows(
        room in 0_u16..70,
        width in 10_u16..130,
        kept in prop::collection::vec(any::<bool>(), 24),
        by_time in any::<bool>(),
        keys in prop::collection::vec(any::<bool>(), 0..40),
    ) {
        let mut home = rough();
        let mut kept = kept.into_iter().cycle();
        home.sessions.retain(|_| kept.next().unwrap_or_default());
        let cx = Cx { width, ..with(room) };
        let mut part = Sessions { by_time, ..Sessions::default() };
        for down in keys {
            let code = if down { Code::Down } else { Code::Up };
            part.key(Key::plain(code), &home, &cx);
            let lines = part.lines(&home, &cx);
            prop_assert!(lines.len() <= usize::from(room).max(1));
            let marked = lines.iter().filter(|line| line.marked).count();
            prop_assert_eq!(marked, usize::from(!lines.is_empty()));
        }
        let rows = part.lines(&home, &cx).len();
        for session in &mut home.sessions {
            session.summary.clear();
        }
        prop_assert_eq!(part.lines(&home, &cx).len(), rows);
    }
}
