// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::tests::{cx, head, text};
use super::*;
use crate::sample::{busy, rough};
use crate::view::{Code, Did, Foot, From, Key, Part, Then};
use proptest::prelude::*;
use vapor_proto::home::{Changing, Live, Now, Place, SessionState};

/// A pane in which the list may take this many rows.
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
    Did::And(Then::Detail(id.into()))
}

// [screen.rows] [sessions.rex-order] [sessions.live]
#[test]
fn the_sessions_stand_in_their_groups_with_what_goes_on_in_each() {
    let home = busy();
    let list = draw(&Sessions::default(), &home, 40);
    assert_eq!(
        list,
        " Vapor  7 sessions
>● Fix the flaky upload test  Cld·clb Opus high          2m
   flaky-upload 4/8 · Editing upload_test.rs  3 in the background
 ! Rotate the signing keys  Cdx·coa Sol high           4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
 ? Add rate limits to the public API  Cld·clb Opus high          3m
   Which store should hold the counters?
 ? Name the new settings page  Cld·clb Sonnet high        2m
   What should the page be called?
 ◇ Compare the two map libraries  Agy·ant Neon high          1m
   Signed out. Sign in to continue.
 ○ Draft the 2.4 release notes  Cld·clb Sonnet high       14m
   PR #402 merged · Lists the new upload lock and nine fixes.
 ○ Trim the install script  Cdx·coa Terra low          1h
   Removed two checks that the package does itself.
 api  4 sessions
 ● Split billing into its own service  Cld·clb Fable max  Ultra   1m
   split-billing 11/40 · review 1/3 · main  4 in the background
 ● Write the billing migration  Cld·clb Opus xhigh         3m
   Compacting its conversation
 ● Port the search filters  Cdx·coa Astra high         5m
   /src/api · main
 ● Cut the cold start time  Cdx·coa Sol xhigh          6m
   PR #421 checks passed · Measuring a cold start · main
 site  1 session
 ○ Fix the pricing table on phones  Cld·clb Sonnet high        2h
   The columns wrap below 400 pixels.
 Outside Rex  1 session folded
 ↺ 12 closed in the last 7 days"
    );
}

// [screen.rows] [screen.widths]
#[test]
fn a_narrow_row_keeps_the_title_and_the_age() {
    let home = busy();
    let cx = Cx {
        width: 33,
        ..with(12)
    };
    let list = text(&Sessions::default().lines(&home, &cx));
    assert_eq!(
        list,
        ">● Fix the flaky upload test    2m
 ! Rotate the signing keys    4m
 ? Add rate … the public API    3m
 ? Name the … settings page    2m
 ◇ Compare … map libraries    1m
 ○ Draft the … release notes   14m
 ○ Trim the install script    1h
 ● Split billin… own service    1m
 ● Write the … migration    3m
 ● Port the search filters    5m
 ● Cut the cold start time    6m
 ○ Fix the … table on phones    2h"
    );
}

// [screen.widths]
#[test]
fn the_words_at_the_right_get_the_cells_that_no_title_needs() {
    let mut home = busy();
    let first = |home: &Home| {
        let cx = Cx {
            width: 50,
            ..with(12)
        };
        let rows = Sessions::default().lines(home, &cx);
        rows.iter().find(|row| row.key == "s0").unwrap().text()
    };
    home.sessions.truncate(1);
    // One cell too few for the level, which the last row has as well.
    let whole = "● Fix the flaky upload test  Cld·clb Opus   2m";
    assert_eq!(first(&home), whole);
    home.sessions[0].title = "Fix the upload test".into();
    let level = "● Fix the upload test  Cld·clb Opus high   2m";
    assert_eq!(first(&home), level);
}

// [screen.rows]
#[test]
fn with_less_room_the_second_rows_go_first_and_then_the_names() {
    let mut home = busy();
    let part = Sessions::default();
    // Twelve titles, three groups, and two rows that lead to other sessions.
    let rows = |home: &Home, room| part.lines(home, &with(room)).len();
    for (room, takes) in [
        (60, 29),
        (29, 29),
        // The last sessions lose their second row first.
        (28, 28),
        (17, 17),
        // Without the names of the groups there are two second rows again.
        (16, 16),
        (14, 14),
        // Without the rows that lead to other sessions.
        (13, 13),
        (12, 12),
        // Some are out of view.
        (11, 11),
        (3, 3),
        (2, 2),
        (1, 1),
        (0, 0),
    ] {
        assert_eq!(rows(&home, room), takes, "{room}");
    }
    assert!(
        draw(&part, &home, 17).contains("\n Vapor") || draw(&part, &home, 17).starts_with(" Vapor")
    );
    assert!(!draw(&part, &home, 16).contains(" Vapor "));
    assert!(draw(&part, &home, 14).ends_with("12 closed in the last 7 days"));
    assert!(!draw(&part, &home, 13).contains("closed"));
    // What the sessions say never moves anything.
    home.live.clear();
    for session in &mut home.sessions {
        session.summary.clear();
    }
    assert_eq!(rows(&home, 60), 29);
    home.sessions.clear();
    home.recently_closed = 0;
    assert_eq!(rows(&home, 60), 0);
}

// [screen.rows]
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
        (rows[0].clone(), rows[5].clone())
    };
    let (first, last) = page(0);
    assert!(first.starts_with(">● Fix the flaky upload test"), "{first}");
    assert_eq!(last, " ↓ 7 more");
    // Nothing moves until the highlight has to.
    let (first, last) = page(4);
    assert!(first.starts_with(" ● Fix the flaky upload test"), "{first}");
    assert_eq!(last, " ↓ 7 more");
    assert_eq!(page(1), (" ↑ 2 more".to_owned(), " ↓ 6 more".to_owned()));
    let (first, last) = page(6);
    assert_eq!(first, " ↑ 7 more");
    assert!(last.starts_with(">○ Fix the pricing table"), "{last}");
    assert_eq!(press(&mut part, &home, 6, Code::Down), Did::Pass);
    // On the way up they also wait until the highlight comes to the first one.
    let titles = |part: &Sessions| {
        let lines = part.lines(&home, &with(6)).into_iter();
        lines.map(|line| line.key).collect::<Vec<_>>()
    };
    let below = titles(&part);
    for _ in 0..4 {
        press(&mut part, &home, 6, Code::Up);
        assert_eq!(titles(&part), below);
    }
    press(&mut part, &home, 6, Code::Up);
    assert_eq!(titles(&part), ["more ↑", "s6", "s7", "s8", "s9", "more ↓"]);
    // Two rows have the session with the highlight, and say how many others there are.
    let two = draw(&part, &home, 2);
    assert!(two.starts_with(">○ Trim the install script"), "{two}");
    assert!(two.ends_with("\n ↓ 5 more"), "{two}");
    // A tap on what is out of view opens the whole list.
    let more = part.lines(&home, &with(6)).remove(0);
    part.tap(&more.tap.unwrap(), &home, &with(6));
    assert!(part.open());
}

// [screen.letters]
#[test]
fn the_highlight_goes_through_the_sessions_and_on_to_the_next_part() {
    let home = busy();
    let mut part = Sessions::default();
    part.enter(From::Above, &home, &with(40));
    assert_eq!(part.at, Item::Session("s0".into()));
    assert_eq!(press(&mut part, &home, 40, Code::Up), Did::Pass);
    // Letters are for the prompt.
    for code in [Code::Char('l'), Code::Backspace, Code::Esc] {
        assert_eq!(press(&mut part, &home, 40, code), Did::Pass);
    }
    press(&mut part, &home, 40, Code::Down);
    assert_eq!(press(&mut part, &home, 40, Code::Enter), opens("s1"));

    part.enter(From::Below, &home, &with(40));
    assert_eq!(part.at, Item::Head(GONE.into()));
    assert_eq!(press(&mut part, &home, 40, Code::Down), Did::Pass);
    press(&mut part, &home, 40, Code::Up);
    press(&mut part, &home, 40, Code::Up);
    assert_eq!(part.at, Item::Session("s11".into()));
    // The search starts from there.
    let mut other = Sessions {
        at: part.at.clone(),
        ..Sessions::default()
    };
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    part.key(find, &home, &with(40));
    press(&mut other, &home, 40, Code::Char('/'));
    for part in [part, other] {
        assert!(part.open());
        assert_eq!(part.at, Item::Session("s11".into()));
    }
}

// [sessions.rex-order]
#[test]
fn a_group_folds_from_any_of_its_sessions_and_unfolds_again() {
    let home = busy();
    let mut part = Sessions {
        at: Item::Session("s8".into()),
        ..Sessions::default()
    };
    press(&mut part, &home, 40, Code::Left);
    assert_eq!(part.at, Item::Head("in api".into()));
    let list = draw(&part, &home, 40);
    assert!(
        list.contains("\n>api") && list.contains("4 sessions folded\n"),
        "{list}"
    );
    assert!(!list.contains("Split billing"), "{list}");
    press(&mut part, &home, 40, Code::Enter);
    assert_eq!(part.at, Item::Session("s7".into()));

    let name = |part: &Sessions| {
        let lines = part.lines(&home, &with(40)).into_iter();
        let mut taps = lines.filter_map(|line| line.tap);
        taps.find(|tap| tap.0 == "head in api").unwrap()
    };
    part.tap(&name(&part), &home, &with(40));
    assert!(part.turned.contains("in api"));
    part.tap(&name(&part), &home, &with(40));
    assert!(part.turned.is_empty());
}

// [sessions.rex-order] [screen.rows]
#[test]
fn one_group_alone_has_its_name_where_nothing_else_needs_the_row() {
    let mut home = busy();
    let of_api = |session: &Session| super::super::group_name(&busy(), session) == "api";
    home.sessions.retain(of_api);
    home.recently_closed = 0;
    let mut part = Sessions::default();
    // Its four sessions have two rows each.
    for (room, rows) in [(8, 8), (9, 9), (40, 9)] {
        let list = draw(&part, &home, room);
        assert_eq!(list.lines().count(), rows, "{list}");
        assert_eq!(list.starts_with(" api  4 sessions\n"), room > 8, "{list}");
    }
    // In a lower pane nothing would say that it is folded, so it never folds.
    assert_eq!(part.lines(&home, &with(40))[0].tap, None);
    press(&mut part, &home, 40, Code::Left);
    part.turned.insert("in api".into());
    let list = draw(&part, &home, 40);
    assert!(list.starts_with(" api  4 sessions\n"), "{list}");
    assert!(list.contains("Split billing"), "{list}");
}

// [screen.tap]
#[test]
fn a_tap_on_either_row_of_a_session_opens_its_pane() {
    let home = busy();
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

// [sessions.chapters]
#[test]
fn chapters_take_the_place_of_the_second_row_and_move_no_other_part() {
    let home = busy();
    let mut part = Sessions::default();
    press(&mut part, &home, 20, Code::Right);
    let list = draw(&part, &home, 20);
    let rows = "
   4  Fix the race          The retry starts before the lock is released.
   3  Reproduce it          Fails 3 times in 50 with two uploads.
   2  Read the queue code   One worker owns the lock, two can retry.
   1  Set up the branch     Tests pass on a fresh checkout.
 ! Rotate the signing keys ";
    assert!(list.contains(rows), "{list}");
    assert_eq!(list.lines().count(), 20);
    // Esc closes them before it does anything else.
    press(&mut part, &home, 20, Code::Down);
    assert_eq!(press(&mut part, &home, 20, Code::Esc), Did::Done);
    assert_eq!(part.at, Item::Session("s0".into()));
    assert_eq!(press(&mut part, &home, 20, Code::Esc), Did::Pass);
}

// [sessions.chapters]
#[test]
fn arrow_shows_live_words_in_a_narrow_pane_before_the_first_chapter() {
    let mut home = busy();
    home.chapters.clear();
    let recent = home.recent.iter_mut().find(|r| r.session == "s0").unwrap();
    let mut latest = recent.moments.last().unwrap().clone();
    latest.kind = vapor_proto::home::MomentKind::Update;
    latest.text = "Checking timing".into();
    recent.moments.push(latest);
    let mut part = Sessions::default();
    let narrow = Cx {
        width: 40,
        beside: None,
        ..with(8)
    };
    assert_eq!(part.key(Key::plain(Code::Right), &home, &narrow), Did::Done);
    let rows = part.lines(&home, &narrow);
    let list = text(&rows);
    assert!(
        list.contains("Checking timing") && list.contains("Answer"),
        "{list}"
    );
    assert!(rows.len() <= 8);
    assert_eq!(
        part.key(Key::plain(Code::Enter), &home, &narrow),
        opens("s0")
    );
    part.key(Key::plain(Code::Left), &home, &narrow);
    assert!(!text(&part.lines(&home, &narrow)).contains("Checking timing"));
}

#[test]
fn opened_chapters_come_into_view_with_their_session() {
    let home = busy();
    let mut part = Sessions::default();
    let keys = |part: &Sessions, room| {
        let lines = part.lines(&home, &with(room)).into_iter();
        lines.map(|line| line.key).collect::<Vec<_>>()
    };
    press(&mut part, &home, 3, Code::Right);
    // Its session stays in view, however many there are.
    assert_eq!(keys(&part, 3), ["s0", "s0/4", "more ↓"]);
    press(&mut part, &home, 6, Code::Left);
    for _ in 0..5 {
        press(&mut part, &home, 6, Code::Down);
    }
    let shut = ["more ↑", "s2", "s3", "s4", "s5", "more ↓"];
    assert_eq!(keys(&part, 6), shut);
    press(&mut part, &home, 6, Code::Right);
    let visible = keys(&part, 6);
    assert!(
        visible.contains(&"s5".into()) && visible.contains(&"s5/2".into()),
        "{visible:?}"
    );
    press(&mut part, &home, 6, Code::Down);
    press(&mut part, &home, 6, Code::Down);
    assert!(keys(&part, 6).contains(&"s5/1".into()));
    press(&mut part, &home, 6, Code::Up);
    press(&mut part, &home, 6, Code::Up);
    assert_eq!(keys(&part, 2), ["s5", "s5/2"]);
}

#[test]
fn the_highlight_stays_at_its_place_when_a_session_ends() {
    let mut home = busy();
    let mut part = Sessions::default();
    part.enter(From::Above, &home, &with(40));
    press(&mut part, &home, 40, Code::Down);
    home.sessions[1].state = SessionState::Closed;
    home.sessions[1].place = Place::Nowhere;
    part.changed(&home, &with(40));
    assert_eq!(part.at, Item::Session("s2".into()));
    // The pane became small, so there is only the heading.
    assert!(part.lines(&home, &with(0)).is_empty());
    let counts = "◎ Sessions · 8 working · 3 done  Rex order · / find";
    assert_eq!(head(&part, &home, 75), counts);
}

#[test]
fn it_asks_for_the_closed_sessions_only_while_it_shows_them() {
    let home = busy();
    let mut part = Sessions::default();
    assert_eq!(part.wants(&home, &with(40)), None);
    part.show = Show::Closed;
    assert!(part.wants(&home, &with(40)).is_some());
    assert_eq!(part.wants(&home, &with(40)), None);
}

// [sessions.live] [screen.foot] [screen.widths]
#[test]
fn switching_rows_render_whole_at_40_60_and_80_columns() {
    for (change, expected, expected_foot) in [
        (
            Changing::Switching,
            vapor_proto::SWITCHING_LOGIN,
            "looking for a login with room",
        ),
        (
            Changing::Login("codex-a".into()),
            "Moving to Codex coa",
            "moving to Codex coa",
        ),
    ] {
        let mut home = busy();
        home.live = vec![
            Now {
                id: "s0".into(),
                live: vec![
                    Live::Doing("Editing upload_test.rs".into()),
                    Live::Changing(change.clone()),
                    Live::Beside(3),
                ],
            },
            Now {
                id: "s9".into(),
                live: vec![Live::Changing(change)],
            },
        ];
        let part = Sessions::default();
        let dense_part = Sessions {
            at: Item::Session("s9".into()),
            ..Sessions::default()
        };
        for width in [40, 60, 80] {
            let cx = Cx {
                width,
                room: Some(40),
                ..cx(width)
            };
            let rows = part.rows(&home, &cx);
            let s0_rows: Vec<_> = rows
                .iter()
                .filter(|(_, line)| line.key == "s0")
                .map(|(_, line)| line)
                .collect();
            assert!(s0_rows.len() >= 2, "{width}: {s0_rows:?}");
            let second = s0_rows.last().unwrap();
            assert_eq!(second.indent, 2, "{width}");
            assert_eq!(second.text(), expected, "{width}");
            assert!(!second.text().contains('…'), "{width}: {}", second.text());
            assert!(
                usize::from(second.indent) + second.text().width() <= usize::from(width),
                "{width}: {}",
                second.text()
            );

            // In a dense pane with no second rows, the footer still surfaces the switch.
            let dense = Cx {
                width,
                room: Some(12),
                ..cx
            };
            let Foot { left, right } = dense_part.foot(&home, &dense);
            let foot = fit::line(left, right, width).text();
            assert!(foot.starts_with(expected_foot), "{width}: {foot:?}");
            assert!(foot.width() <= usize::from(width), "{width}: {foot:?}");
            assert!(!foot.contains('…'), "{width}: {foot:?}");
        }
    }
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
        keys in prop::collection::vec(0_usize..5, 0..40),
    ) {
        let mut home = rough();
        let mut kept = kept.into_iter().cycle();
        home.sessions.retain(|_| kept.next().unwrap_or_default());
        let cx = Cx { width, ..with(room) };
        let mut part = Sessions { by_time, ..Sessions::default() };
        for key in keys {
            let codes = [Code::Down, Code::Up, Code::Right, Code::Left, Code::Tab];
            part.key(Key::plain(codes[key]), &home, &cx);
            let lines = part.lines(&home, &cx);
            prop_assert!(lines.len() <= usize::from(room));
            let marked = lines.iter().filter(|line| line.marked).count();
            let items = part.rows(&home, &cx).iter().any(|(item, _)| item.is_some());
            prop_assert_eq!(marked, usize::from(items));
        }
        let rows = part.lines(&home, &cx).len();
        for session in &mut home.sessions {
            session.summary.clear();
        }
        home.live.clear();
        prop_assert_eq!(part.lines(&home, &cx).len(), rows);
    }
}
