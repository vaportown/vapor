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

// [screen.rows] [sessions.count] [sessions.live]
#[test]
fn the_sessions_show_what_is_waiting_then_what_finished_then_what_is_running() {
    let home = busy();
    let list = draw(&Sessions::default(), &home, 40);
    assert_eq!(
        list,
        ">! Rotate the signing keys  Vapor Cdx·coa Sol high      4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
 ? Add rate limits to the public API  Vapor Cld·clb Opus high     3m
   Which store should hold the counters?
 ? Name the new settings page  Vapor Cld·clb Sonnet high   2m
   What should the page be called?
 ◇ Compare the two map libraries  Vapor Agy·ant Neon high     1m
   Signed out. Sign in to continue.
 ○ Fix the pricing table on phones  site  Cld·clb Sonnet high   2h
   The columns wrap below 400 pixels.
 ○ Trim the install script  Vapor Cdx·coa Terra low     1h
   Removed two checks that the package does itself.
 ○ Draft the 2.4 release notes  Vapor Cld·clb Sonnet high  14m
   PR #402 merged · Lists the new upload lock and nine fixes.
 ● Cut the cold start time  api   Cdx·coa Sol xhigh     6m
   PR #421 checks passed · Measuring a cold start · main
 ● Port the search filters  api   Cdx·coa Astra high    5m
   main
 ● Write the billing migration  api   Cld·clb Opus xhigh    3m
   Compacting its conversation
 ● Split billing into its own service  api   Cld·clb Fable ultra   1m
   split-billing 11/40 · review 1/3 · main  4 in the background
 ● Fix the flaky upload test  Vapor Cld·clb Opus high     2m
   flaky-upload 4/8 · Editing upload_test.rs  3 in the background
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
        ">! Rotate the signing keys    4m
 ? Add rate … the public API    3m
 ? Name the … settings page    2m
 ◇ Compare … map libraries    1m
 ○ Fix the … table on phones    2h
 ○ Trim the install script    1h
 ○ Draft the … release notes   14m
 ● Cut the cold start time    6m
 ● Port the search filters    5m
 ● Write the … migration    3m
 ● Split billin… own service    1m
 ● Fix the flaky upload test    2m"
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
fn with_less_room_the_titles_come_before_details_and_history() {
    let mut home = busy();
    let part = Sessions::default();
    let rows = |home: &Home, room| part.lines(home, &with(room)).len();
    for room in 0..=32 {
        assert_eq!(rows(&home, room), usize::from(room.min(26)), "{room}");
    }
    assert!(draw(&part, &home, 14).ends_with("12 closed in the last 7 days"));
    assert!(!draw(&part, &home, 13).contains("closed"));
    home.live.clear();
    for session in &mut home.sessions {
        session.summary.clear();
    }
    assert_eq!(rows(&home, 60), 26);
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
    assert!(first.starts_with(">! Rotate the signing keys"), "{first}");
    assert_eq!(last, " ↓ 7 more");
    // Nothing moves until the highlight has to.
    let (first, last) = page(4);
    assert!(first.starts_with(" ! Rotate the signing keys"), "{first}");
    assert_eq!(last, " ↓ 7 more");
    assert_eq!(page(1), (" ↑ 2 more".to_owned(), " ↓ 6 more".to_owned()));
    let (first, last) = page(6);
    assert_eq!(first, " ↑ 7 more");
    assert!(last.starts_with(">● Fix the flaky upload"), "{last}");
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
    assert_eq!(titles(&part), ["more ↑", "s5", "s10", "s9", "s8", "more ↓"]);
    // Two rows have the session with the highlight, and say how many others there are.
    let two = draw(&part, &home, 2);
    assert!(two.starts_with(">○ Draft the 2.4 release notes"), "{two}");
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
    assert_eq!(part.at, Item::Session("s1".into()));
    assert_eq!(press(&mut part, &home, 40, Code::Up), Did::Pass);
    // Letters are for the prompt.
    for code in [Code::Char('l'), Code::Backspace, Code::Esc] {
        assert_eq!(press(&mut part, &home, 40, code), Did::Pass);
    }
    press(&mut part, &home, 40, Code::Down);
    assert_eq!(press(&mut part, &home, 40, Code::Enter), opens("s2"));

    part.enter(From::Below, &home, &with(40));
    assert_eq!(part.at, Item::Head(GONE.into()));
    assert_eq!(press(&mut part, &home, 40, Code::Down), Did::Pass);
    press(&mut part, &home, 40, Code::Up);
    press(&mut part, &home, 40, Code::Up);
    assert_eq!(part.at, Item::Session("s0".into()));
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
        assert_eq!(part.at, Item::Session("s0".into()));
    }
}

// [sessions.count]
#[test]
fn outside_sessions_fold_without_hiding_rex_sessions() {
    let home = busy();
    let mut part = Sessions::default();
    let tap = |part: &Sessions| {
        part.lines(&home, &with(40))
            .into_iter()
            .filter_map(|line| line.tap)
            .find(|tap| tap.0 == "head outside")
            .unwrap()
    };
    part.tap(&tap(&part), &home, &with(40));
    assert_eq!(part.at, Item::Session("s12".into()));
    press(&mut part, &home, 40, Code::Left);
    assert_eq!(part.at, Item::Head(OUTSIDE.into()));
    assert!(!draw(&part, &home, 40).contains("Check the backup"));
    press(&mut part, &home, 40, Code::Enter);
    assert!(draw(&part, &home, 40).contains("Check the backup"));
    part.tap(&tap(&part), &home, &with(40));
    assert!(!part.outside_open);
}

// [sessions.count] [screen.rows]
#[test]
fn custom_group_names_follow_the_session_when_it_moves() {
    let mut home = busy();
    home.sessions.truncate(1);
    home.groups[0].name = "Books".into();
    let part = Sessions::default();
    let title = |home: &Home| part.lines(home, &with(40))[0].text();
    assert!(title(&home).contains("Books"));
    if let Place::Rex { group, .. } = &mut home.sessions[0].place {
        *group = "api".into();
    }
    assert!(title(&home).contains("api"));
    assert!(!title(&home).contains("Books"));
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
    let mut part = Sessions {
        at: Item::Session("s0".into()),
        ..Sessions::default()
    };
    press(&mut part, &home, 20, Code::Right);
    let list = draw(&part, &home, 20);
    let rows = "
   4  Fix the race          The retry starts before the lock is released.
   3  Reproduce it          Fails 3 times in 50 with two uploads.
   2  Read the queue code   One worker owns the lock, two can retry.
   1  Set up the branch     Tests pass on a fresh checkout.
 Outside Rex";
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
    let mut part = Sessions {
        at: Item::Session("s0".into()),
        ..Sessions::default()
    };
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
    let mut home = busy();
    // Give the two sessions with chapters positions zero and five.
    for (index, s) in home.sessions.iter_mut().take(12).enumerate() {
        s.state = SessionState::Working;
        s.repository = Some("test".into());
        s.started = index as u64;
    }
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
    assert_eq!(part.at, Item::Session("s1".into()));
    home.sessions[1].state = SessionState::Closed;
    home.sessions[1].place = Place::Nowhere;
    part.changed(&home, &with(40));
    assert_eq!(part.at, Item::Session("s2".into()));
    // The pane became small, so there is only the heading.
    assert!(part.lines(&home, &with(0)).is_empty());
    let counts = "◎ Sessions · 3 need you · 3 done · 5 working  / find";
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
        outside_open in any::<bool>(),
        keys in prop::collection::vec(0_usize..5, 0..40),
    ) {
        let mut home = rough();
        let mut kept = kept.into_iter().cycle();
        home.sessions.retain(|_| kept.next().unwrap_or_default());
        let cx = Cx { width, ..with(room) };
        let mut part = Sessions { outside_open, ..Sessions::default() };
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
