// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::home::{Live, MomentKind, Now, Recent, SessionInput};

pub(super) fn day() -> Home {
    let mut home = sample::busy();
    home.needs.clear();
    home.live.clear();
    home.recent.clear();
    for (i, session) in home.sessions.iter_mut().enumerate() {
        session.updated = sample::NOW - i as u64 * 60;
        if session.state == SessionState::NeedsYou {
            session.state = SessionState::Working;
        }
    }
    home
}

fn cards(screen: &mut Screen) -> Vec<String> {
    let mut ids: Vec<_> = screen
        .frame()
        .rows
        .iter()
        .filter(|r| r.region == Region::Side && r.which == Which::Sessions)
        .filter_map(|r| r.tap.as_ref()?.0.strip_prefix("open ").map(str::to_owned))
        .collect();
    ids.dedup();
    ids
}

// [queue.person-answers] Waiting for evidence should not displace the activity feed.
#[test]
fn waiting_for_the_agent_leaves_updates_in_view() {
    let mut home = day();
    let mut need = sample::busy()
        .needs
        .into_iter()
        .find(|n| n.reply == Reply::Text)
        .unwrap();
    need.reply = Reply::Pane;
    need.decision = Some(vapor_proto::home::Decision {
        comparison: true,
        original: None,
        requested: true,
    });
    assert!(need.waiting_for_info());
    let mut screen = opened(home.clone(), true, 240, 43);
    let before = cards(&mut screen);
    assert!(!before.is_empty());
    home.needs.push(need);
    change(
        &mut screen,
        HomeChange {
            needs: Some(home.needs.clone()),
            ..Default::default()
        },
        1_000,
    );
    assert_eq!(cards(&mut screen), before);
    let revised = &mut home.needs[0];
    revised.seen = "revised".into();
    revised.decision.as_mut().unwrap().requested = false;
    revised.reply = Reply::Text;
    change(
        &mut screen,
        HomeChange {
            needs: Some(home.needs),
            ..Default::default()
        },
        2_000,
    );
    assert!(!screen.side.feed.showing());
}

fn position(screen: &mut Screen, region: Region, id: &str) -> (u16, u16) {
    let row = screen
        .frame()
        .rows
        .iter()
        .find(|r| r.region == region && r.key == id)
        .unwrap();
    (row.margins.left + 3, row.y)
}

fn change(screen: &mut Screen, mut next: HomeChange, ms: u64) {
    next.version = screen.home.version + 1;
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(next))), ms);
    screen.settle(ms);
    screen.frame();
}

pub(super) fn say(screen: &mut Screen, id: &str, words: &str, ms: u64) {
    let mut moment = sample::busy().recent.remove(0).moments.remove(0);
    moment.kind = MomentKind::Update;
    moment.at = sample::NOW + ms / 1000;
    moment.text = words.into();
    let recent = Recent {
        session: id.into(),
        seq: ms,
        more: false,
        turn: None,
        moments: vec![moment],
    };
    change(
        screen,
        HomeChange {
            recent: vec![recent],
            ..Default::default()
        },
        ms,
    );
}

// [sessions.live] [screen.fast]
#[test]
fn idle_preview_shows_recent_sessions_and_batches_moves_without_hiding_words() {
    for cols in [219, 240, 282] {
        let mut screen = opened(day(), true, cols, 43);
        let first = cards(&mut screen);
        assert!(
            first.starts_with(&["s0".into(), "s1".into(), "s2".into()]),
            "{first:?}"
        );
        screen.settle(0);
        let visible = screen.look.sent.clone().unwrap();
        assert!(!visible.detail);
        assert_eq!(visible.sessions, first);
        assert!(visible.rows.iter().all(|id| !first.contains(id)));
        assert!(
            screen
                .effects()
                .iter()
                .all(|e| !matches!(e, Effect::Ask(_, HomeRequest::Input { .. })))
        );

        say(&mut screen, "s1", "First update", 1000);
        assert!(text(&mut screen).contains("First update"));
        say(&mut screen, "s2", "Second update", 2000);
        assert_eq!(cards(&mut screen), first);
        assert_eq!(screen.wake_at(), Some(4000));
        screen.settle(4000);
        let next = cards(&mut screen);
        assert_eq!(&next[..3], &["s2", "s1", "s0"]);
        assert_eq!(next.len(), first.len());
        assert_eq!(screen.focus, Which::Prompt);
        assert_eq!(screen.wake_at(), None);
    }
}

// [screen.tap] [screen.widths] [sessions.open]
#[test]
fn tapping_the_grid_without_hover_returns_to_the_grid_even_beside_updates() {
    for cols in [92, 120, 218, 219, 282] {
        let mut home = day();
        // The grid orders working sessions by project. Keep the second
        // update on screen even when the preceding cards wrap.
        home.sessions[1].repository = Some("accounts".into());
        let mut screen = opened(home, true, cols, 43);
        assert_eq!(!cards(&mut screen).is_empty(), cols >= 219);
        let (col, row) = position(&mut screen, Region::Tiles, "s1");
        screen.input(Input::Tap { col, row }, 1_000);
        assert_eq!(screen.reading_session(), Some("s1"));
        screen.resize(240, 43);
        say(&mut screen, "s2", "Another session", 5_000);
        assert_eq!(screen.reading_session(), Some("s1"));
        assert!(!screen.side.feed.showing());
        press(&mut screen, Code::Esc, 6_000);
        assert_eq!(
            screen.highlighted(),
            Some((Which::Sessions, "s1".into())),
            "{cols}"
        );
    }
}

pub(super) fn card_text(screen: &mut Screen, region: Region, id: &str) -> String {
    screen
        .frame()
        .rows
        .iter()
        .filter(|row| row.region == region && row.key == id)
        .flat_map(|row| &row.spots)
        .filter_map(|spot| match &spot.what {
            What::Words(words, _) => Some(words.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// [sessions.live] A repeated headline adds no summary in either column.
#[test]
fn the_grid_and_updates_each_show_a_turn_check_once() {
    let mut home = day();
    let end = vapor_proto::home::TurnEnd::Checking;
    let s = &mut home.sessions[0];
    s.state = SessionState::Done;
    s.turn_end = Some(end);
    s.summary = end.label().into();
    let mut screen = opened(home, true, 240, 48);
    for region in [Region::Tiles, Region::Side] {
        let words = card_text(&mut screen, region, "s0");
        assert_eq!(words.matches(end.label()).count(), 1, "{region:?} {words}");
    }
}

// [sessions.live] Both panels show the live status while a login switches.
#[test]
fn a_login_switch_shows_once_per_card_and_keeps_the_next_summary() {
    let mut home = day();
    let status = vapor_proto::SWITCHING_LOGIN;
    home.live.push(Now {
        id: "s0".into(),
        live: vec![Live::Changing(vapor_proto::home::Changing::Switching)],
    });
    home.sessions[0].state = SessionState::Working;
    home.sessions[0].turn_end = None;
    for summary in [status, "Tests passed."] {
        home.sessions[0].summary = summary.into();
        let mut screen = opened(home.clone(), true, 240, 90);
        for region in [Region::Tiles, Region::Side] {
            let words = card_text(&mut screen, region, "s0");
            assert_eq!(words.matches(status).count(), 1, "{region:?} {words}");
            assert!(words.contains(summary), "{region:?} {words}");
        }
    }
}

// [sessions.live]
#[test]
fn updates_show_each_landing_watch_once_before_the_transcript_arrives() {
    let mut home = day();
    let session = &mut home.sessions[0];
    session.state = SessionState::Done;
    session.turn_end = Some(vapor_proto::home::TurnEnd::Landing);
    session.summary = "demo/app#7 1/3 checks passed · demo/app#8 held · demo/app#9 merging".into();
    let mut screen = opened(home, true, 219, 43);
    let shown = card_text(&mut screen, Region::Side, "s0");
    for watch in ["demo/app#7", "demo/app#8", "demo/app#9"] {
        assert_eq!(shown.matches(watch).count(), 1, "{shown}");
    }
}

// [sessions.live] [sessions.open]
#[test]
fn done_opens_from_the_grid_without_offering_a_reply_in_updates() {
    let mut home = day();
    let done = &mut home.sessions[0];
    done.state = SessionState::Done;
    done.place = vapor_proto::home::Place::Nowhere;
    // A previous interruption must not turn a finished answer into a reopen.
    done.cut_off = true;
    let id = done.id.clone();
    let mut screen = opened(home, true, 240, 43);
    let updates = cards(&mut screen);
    assert!(!updates.is_empty() && !updates.contains(&id));
    let (col, row) = position(&mut screen, Region::Tiles, &id);
    screen.input(Input::Tap { col, row }, 1_000);
    assert!(text(&mut screen).contains("FINAL ANSWER"));
    assert!(!screen.side.feed.showing());
    assert!(screen.effects().iter().all(|e| !matches!(
        e,
        Effect::Ask(_, HomeRequest::Input { .. } | HomeRequest::Open { .. })
    )));
    press(&mut screen, Code::Esc, 2_000);
    assert_eq!(screen.highlighted(), Some((Which::Sessions, id)));
}

// [screen.tap] [sessions.open]
#[test]
fn scrolling_and_reading_an_update_keep_the_same_session_and_drafts() {
    let mut screen = opened(day(), true, 240, 32);
    screen.input(Input::Paste("New project".into()), 500);
    let first = cards(&mut screen);
    let col = screen.columns.side.unwrap().left + 4;
    let grid = screen.tiles.scroll.offset;
    let missions = screen.missions.scroll.offset;
    screen.input(Input::Wheel { by: 1, col, row: 5 }, 1000);
    let scrolled = cards(&mut screen);
    assert_eq!(scrolled[0], first[1]);
    assert_eq!(screen.tiles.scroll.offset, grid);
    assert_eq!(screen.missions.scroll.offset, missions);
    say(&mut screen, "s6", "A later reply", 6000);
    assert_eq!(cards(&mut screen), scrolled);
    let id = &scrolled[1];
    let row = screen
        .frame()
        .rows
        .iter()
        .filter(|r| r.region == Region::Side && r.key == *id)
        .nth(2)
        .unwrap()
        .y;
    screen.effects();
    screen.input(Input::Tap { col, row }, 7000);
    assert_eq!(screen.reading_session(), Some(id.as_str()));
    assert!(screen.effects().iter().any(|e| matches!(e,
        Effect::Ask(_, HomeRequest::Input { action: SessionInput::Read {session} }) if session == id
    )));
    screen.input(Input::Paste("A reply".into()), 7100);
    say(&mut screen, "s0", "Other work", 12000);
    assert_eq!(screen.reading_session(), Some(id.as_str()));
    assert!(text(&mut screen).contains("A reply"));
    press(&mut screen, Code::Esc, 13000);
    assert_eq!(cards(&mut screen), scrolled);
    assert_eq!(draft(&screen), "New project");
    press(&mut screen, Code::PageUp, 14000);
    assert_eq!(cards(&mut screen)[0], "s0");
    let (col, row) = position(&mut screen, Region::Tiles, id);
    screen.input(Input::Tap { col, row }, 15000);
    assert!(text(&mut screen).contains("A reply"));
}

// [sessions.live] [screen.tap]
#[test]
fn a_scrolled_page_keeps_its_place_across_a_reconnect_until_latest_is_clicked() {
    let mut screen = opened(day(), true, 219, 32);
    let first = cards(&mut screen);
    press(&mut screen, Code::PageDown, 500);
    let second = cards(&mut screen);
    assert!(second.iter().all(|id| !first.contains(id)));
    // The whole first page went away and a later answer came in while
    // disconnected. This puts the old second page at offset zero.
    let skipped = HomeChange {
        version: screen.home.version + 2,
        ..Default::default()
    };
    screen.daemon(
        FromDaemon::Event(HomeEvent::Change(Box::new(skipped))),
        1000,
    );
    assert!(screen.effects().iter().any(|e| matches!(e, Effect::Reopen)));
    let mut back = day();
    back.sessions.retain(|s| !first.contains(&s.id));
    back.sessions
        .iter_mut()
        .find(|s| s.id == "s9")
        .unwrap()
        .updated = sample::NOW + 5;
    screen.daemon(all(back), 5000);
    assert_eq!(cards(&mut screen), second);
    let latest = screen
        .frame()
        .rows
        .iter()
        .find_map(|r| {
            let spot = r
                .spots
                .iter()
                .find(|s| s.tap.as_ref().is_some_and(|t| t.0 == feed::LATEST))?;
            Some(Input::Tap {
                col: spot.x,
                row: r.y,
            })
        })
        .unwrap();
    screen.input(latest, 6000);
    assert_eq!(cards(&mut screen)[0], "s9");
    assert_eq!(screen.focus, Which::Prompt);
    assert_eq!(screen.reading_session(), None);
}

// [sessions.live] A pointer exit counts even before there is a feed to show.
#[test]
fn leaving_the_only_session_allows_later_updates_without_another_pointer_event() {
    let mut home = day();
    let second = home.session("s1").unwrap().clone();
    home.sessions.retain(|s| s.id == "s0");
    let mut screen = opened(home, true, 240, 32);
    point_at_session(&mut screen, "s0", 1000);
    screen.input(Input::Point { col: 4, row: 0 }, 1500);
    screen.frame();
    assert!(!screen.side.feed.showing());
    change(
        &mut screen,
        HomeChange {
            sessions: vec![second],
            ..Default::default()
        },
        2000,
    );
    assert_eq!(cards(&mut screen), ["s0", "s1"]);
}

// [screen.tap] [sessions.live]
#[test]
fn a_mission_preview_gives_way_to_updates_after_leaving_the_tile() {
    let mut screen = opened(day(), true, 282, 49);
    let (col, row) = position(&mut screen, Region::Tiles, "m0");
    screen.input(Input::Point { col, row }, 1_000);
    screen.frame();
    assert_eq!(screen.side.shown, Some((Which::Missions, "m0".into())));
    screen.input(Input::Point { col, row: 0 }, 2_000);
    assert!(cards(&mut screen).is_empty());
    screen.settle(2_000 + HOLD);
    assert!(cards(&mut screen).len() >= 2);
    assert_eq!(screen.focus, Which::Prompt);
}

// [sessions.open] [sessions.live]
#[test]
fn opening_an_outside_update_selects_that_session_in_a_crowded_grid() {
    let mut home = day();
    let outside = home
        .sessions
        .iter_mut()
        .find(|s| s.place == vapor_proto::home::Place::Elsewhere)
        .unwrap();
    outside.updated = sample::NOW + 1;
    let id = outside.id.clone();
    let mut screen = opened(home, true, 219, 20);
    assert_eq!(cards(&mut screen)[0], id);
    assert!(screen.tiles.wall.find(&id).is_none());
    let (col, row) = position(&mut screen, Region::Side, &id);
    screen.input(Input::Tap { col, row }, 1_000);
    screen.frame();
    assert_eq!(screen.reading_session(), Some(id.as_str()));
    assert_eq!(screen.tiles.at.as_ref().map(|at| &at.0), Some(&id));
}

// [screen.tap] [sessions.live]
#[test]
fn a_request_stays_in_reach_across_the_gutter_and_releases_the_preview_when_resolved() {
    let home = sample::busy();
    let second = home.needs[1].clone();
    let mut screen = opened(home, true, 240, 49);
    let row = screen
        .frame()
        .rows
        .iter()
        .find(|r| r.region == Region::Main && r.which == Which::Queue && is_about(&r.key, &second))
        .unwrap();
    let (col, row) = (row.margins.left, row.y);
    for col in [
        col,
        screen.columns.main.end(),
        screen.columns.side.unwrap().left,
    ] {
        screen.input(Input::Point { col, row }, 1000);
        screen.frame();
        assert!(
            screen
                .side
                .shown
                .as_ref()
                .is_some_and(|(part, key)| *part == Which::Queue && is_about(key, &second))
        );
    }
    change(
        &mut screen,
        HomeChange {
            needs: Some(vec![]),
            ..Default::default()
        },
        2000,
    );
    assert!(cards(&mut screen).len() > 1);
    assert!(screen.side.pointed.is_none());
}

// [sessions.live] [screen.tap] [screen.widths]
#[test]
fn hover_reads_one_session_then_holds_the_feed_under_the_pointer() {
    let mut screen = opened(day(), true, 282, 49);
    let first = cards(&mut screen);
    point_at_session(&mut screen, "s1", 1000);
    assert!(!screen.side.feed.showing());
    screen.input(Input::Point { col: 4, row: 0 }, 1500);
    assert_eq!(cards(&mut screen), first);
    let (col, row) = position(&mut screen, Region::Side, "s1");
    screen.input(Input::Point { col, row }, 2000);
    let live = vec![Now {
        id: "s9".into(),
        live: vec![Live::Output {
            at: sample::NOW + 5,
            count: 80,
        }],
    }];
    change(
        &mut screen,
        HomeChange {
            live,
            ..Default::default()
        },
        5000,
    );
    assert_eq!(cards(&mut screen), first);
    assert!(
        screen
            .frame()
            .rows
            .iter()
            .any(|r| r.region == Region::Tiles && r.key == "s1" && r.shown)
    );
    screen.input(Input::Point { col: 4, row: 0 }, 5100);
    assert_eq!(cards(&mut screen)[0], "s9");
    assert_eq!(screen.focus, Which::Prompt);
    for width in [40, 60, 80, 91, 92, 120, 218] {
        screen.resize(width, 32);
        assert!(cards(&mut screen).is_empty());
    }
    screen.resize(219, 32);
    assert!(cards(&mut screen).len() >= 2);
    change(
        &mut screen,
        HomeChange {
            needs: Some(sample::busy().needs),
            ..Default::default()
        },
        6000,
    );
    assert!(!screen.side.feed.showing());
    assert!(
        screen
            .frame()
            .rows
            .iter()
            .any(|r| r.region == Region::Side && r.which == Which::Queue)
    );
}

// [screen.guard] [screen.tap]
#[test]
fn a_moved_card_waits_for_a_tap_and_a_vanished_card_cannot_open_its_replacement() {
    let mut screen = opened(day(), true, 219, 36);
    let (col, row) = position(&mut screen, Region::Side, "s0");
    say(&mut screen, "s2", "Finished the run", 5000);
    assert_eq!(cards(&mut screen)[0], "s2");
    screen.input(Input::Tap { col, row }, 5100);
    assert_eq!(screen.reading_session(), None);
    change(
        &mut screen,
        HomeChange {
            gone: vec!["s2".into()],
            ..Default::default()
        },
        6000,
    );
    screen.input_at(Input::Tap { col, row }, 6050, 5999);
    assert_eq!(screen.reading_session(), None);
    assert!(!cards(&mut screen).iter().any(|id| id == "s2"));
    assert!(screen.effects().iter().all(|e| !matches!(
        e,
        Effect::Ask(_, HomeRequest::Input { .. } | HomeRequest::Open { .. })
    )));
    screen.input(Input::Tap { col, row }, 6600);
    assert_eq!(screen.reading_session(), Some("s0"));
}
