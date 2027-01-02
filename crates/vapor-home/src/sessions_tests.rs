// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::fit;
use crate::sample::{NOW, busy};
use crate::view::Piece;
use proptest::prelude::*;

pub(super) fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 20,
        focused: true,
        now: NOW,
        utc_offset: 0,
        pictures: false,
        room: None,
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
    }
}

fn draw(part: &Sessions, home: &Home, width: u16) -> String {
    text(&part.lines(home, &cx(width)))
}

/// The row with the words of the heading.
fn heading(part: &Sessions, home: &Home, width: u16) -> Line {
    let head = part.head(home, &cx(width)).unwrap();
    head.rows(width, false, true).remove(0)
}

/// The heading in a pane of this width.
pub(super) fn head(part: &Sessions, home: &Home, width: u16) -> String {
    heading(part, home, width).text()
}

pub(super) fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let mark = if line.marked {
            '>'
        } else {
            line.edge.unwrap_or(' ')
        };
        let text = format!("{mark}{}{}", " ".repeat(line.indent.into()), line.text());
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

/// The previous shortcut for switching to newest first.
const SORT: Key = Key {
    shift: true,
    ..Key::plain(Code::Tab)
};

fn press(part: &mut Sessions, home: &Home, codes: &[Code]) -> Did {
    let mut did = Did::Done;
    for code in codes {
        did = part.key(Key::plain(*code), home, &cx(75));
    }
    did
}

fn say(part: &mut Sessions, home: &Home, words: &str) -> Did {
    let mut did = Did::Done;
    for letter in words.chars() {
        did = press(part, home, &[Code::Char(letter)]);
    }
    did
}

fn opened(home: &Home) -> Sessions {
    let mut part = Sessions::default();
    press(&mut part, home, &[Code::Enter]);
    assert!(part.open());
    part
}

/// The titles on screen, from the top.
fn titles(part: &Sessions, home: &Home) -> Vec<String> {
    let cx = Cx {
        room: Some(40),
        ..cx(75)
    };
    let items = part.items(home, &cx).into_iter();
    let titles = items.filter_map(|item| match item {
        Item::Session(id) => part.all(home).find(|s| s.id == id).map(|s| s.title.clone()),
        _ => None,
    });
    titles.collect()
}

fn asks(did: &Did) -> Option<&HomeRequest> {
    match did {
        Did::And(Then::Ask(request)) => Some(request),
        _ => None,
    }
}

/// The question for the closed sessions that fit these words.
fn closed(words: &str) -> HomeRequest {
    HomeRequest::FindClosed {
        words: words.into(),
    }
}

/// The daemon answers that question with these sessions, by their IDs and titles.
fn answer(part: &mut Sessions, home: &Home, words: &str, found: &[(&str, &str)]) {
    let sessions = found.iter().map(|(id, title)| Session {
        id: (*id).into(),
        title: (*title).into(),
        ..busy().sessions.remove(13)
    });
    let reply = HomeReply::Found {
        sessions: sessions.collect(),
        chapters: Vec::new(),
    };
    let did = part.reply_to(&closed(words), reply, home, &cx(75));
    assert_eq!(did, Did::Done);
}

// [sessions.count] [sessions.search] [screen.widths]
#[test]
fn open_sessions_keep_their_places_through_state_changes() {
    let mut home = busy();
    home.sessions.truncate(7);
    home.recently_closed = 0;
    home.chapters.clear();
    home.live.clear();
    let states = [
        ("Bay", SessionState::Working, 1),
        ("Bay", SessionState::Done, 2),
        ("Ash", SessionState::NeedsYou, 5),
        ("Ash", SessionState::Done, 5),
        ("ash", SessionState::Done, 3),
        ("Bay", SessionState::NeedsYou, 1),
        ("Ash", SessionState::Working, 3),
    ];
    for (s, (repo, state, start)) in home.sessions.iter_mut().zip(states) {
        s.state = state;
        s.repository = Some(repo.into());
        s.started = start;
    }
    let mut part = Sessions::default();
    let expected = ["s2", "s5", "s4", "s3", "s1", "s6", "s0"];
    let check = |part: &Sessions, home: &Home, expected: &[&str]| {
        for width in [40, 60, 80, 240] {
            let cx = Cx {
                tiles: width == 240,
                room: Some(30),
                ..cx(width)
            };
            let ids: Vec<String> = if cx.tiles {
                part.tiles(home, &cx)
                    .groups
                    .into_iter()
                    .flat_map(|group| group.items)
                    .collect()
            } else {
                part.items(home, &cx)
                    .into_iter()
                    .filter_map(|item| match item {
                        Item::Session(id) => Some(id),
                        _ => None,
                    })
                    .collect()
            };
            assert_eq!(ids, expected, "width {width}");
        }
    };
    part.changed(&home, &cx(60));
    check(&part, &home, &expected);
    part.start(&home, &cx(60));
    press(&mut part, &home, &[Code::Down]);
    home.sessions.reverse();
    for (index, s) in home.sessions.iter_mut().enumerate() {
        s.updated += index as u64 * 300;
        s.title = format!("New title {index}");
        if let Place::Rex { order, .. } = &mut s.place {
            *order = index as u32;
        }
    }
    part.changed(&home, &cx(60));
    check(&part, &home, &expected);
    assert_eq!(part.at, Item::Session("s5".into()));
    home.sessions
        .iter_mut()
        .find(|s| s.id == "s5")
        .unwrap()
        .state = SessionState::Working;
    part.changed(&home, &cx(60));
    check(&part, &home, &expected);
    // A new question takes priority. On answering, the same session
    // returns to its spot even if its status has changed.
    home.sessions[0].state = SessionState::NeedsYou;
    part.changed(&home, &cx(60));
    check(&part, &home, &["s2", "s6", "s5", "s4", "s3", "s1", "s0"]);
    home.sessions[0].state = SessionState::Done;
    part.changed(&home, &cx(60));
    check(&part, &home, &expected);
    assert_eq!(
        press(&mut part, &home, &[Code::Enter]),
        Did::And(Then::Detail("s5".into()))
    );
}

// [sessions.count] [sessions.open] [sessions.search]
#[test]
fn finished_answers_stay_in_the_main_list_and_out_of_closed_history() {
    use vapor_proto::home::TurnEnd;
    let mut home = busy();
    home.sessions.retain(|s| {
        matches!(
            s.id.as_str(),
            "s0" | "s1" | "s2" | "s3" | "s4" | "s12" | "s13" | "m0-chat"
        )
    });
    for session in &mut home.sessions {
        session.title = "Find this".into();
        if matches!(session.id.as_str(), "s0" | "m0-chat") {
            session.state = SessionState::Done;
            session.place = Place::Nowhere;
        }
    }
    for (session, end) in
        home.sessions[2..5]
            .iter_mut()
            .zip([TurnEnd::Checking, TurnEnd::Landing, TurnEnd::Input])
    {
        session.state = SessionState::Done;
        session.turn_end = Some(end);
    }
    let mut part = opened(&home);
    assert_eq!(
        head(&part, &home, 90),
        "◎ Sessions · 1 needs you · 1 done · 1 idle · 1 landing · 1 working"
    );
    for width in [26, 30, 40] {
        let title = head(&part, &home, width);
        assert_eq!(title.matches('1').count(), 5, "{title}");
        assert!(title.width() <= usize::from(width), "{width}: {title}");
    }
    let list = part.listed(&home);
    let ids: Vec<_> = list.main.iter().map(|s| &*s.id).collect();
    assert_eq!(ids, ["s1", "s0", "s4", "s3", "s2"]);
    assert_eq!(list.outside.len(), 1);
    assert_eq!(list.outside[0].id, "s12");
    say(&mut part, &home, "find");
    assert_eq!(part.results(&home), "5 open · 1 done · 1 closed");
    part.show(Show::Closed, &home, &cx(75));
    assert_eq!(part.results(&home), "1 closed");
    assert_eq!(part.listed(&home).main[0].id, "s13");
}

// [sessions.count]
#[test]
fn the_last_row_leads_to_the_closed_sessions_and_esc_leads_back() {
    let mut home = Home::empty();
    home.recently_closed = 12;
    for tiles in [false, true] {
        for tap in [false, true] {
            let mut part = Sessions::default();
            let cx = Cx {
                tiles,
                room: Some(20),
                ..cx(60)
            };
            let lines = if tiles {
                let wall = part.tiles(&home, &cx);
                let key = &wall.groups[0].items[0];
                part.go_to(key, &home, &cx);
                part.tile(key, &home, &cx)
            } else {
                part.lines(&home, &cx)
            };
            let row = text(&lines);
            assert_eq!(
                row.trim_start_matches(['>', ' ']),
                "↺ 12 closed in the last 7 days"
            );
            assert_eq!(part.wants(&home, &cx), None);
            if tap {
                part.tap(lines[0].tap.as_ref().unwrap(), &home, &cx);
            } else {
                part.key(Key::plain(Code::Enter), &home, &cx);
            }
            assert_eq!((part.open(), part.show), (false, Show::Closed));
            assert_eq!(part.wants(&home, &cx), Some(closed("")));
            let esc = Key::plain(Code::Esc);
            assert_eq!(part.key(esc, &home, &cx), Did::Done);
            assert_eq!(part.show, Show::All);
            assert_eq!(part.key(esc, &home, &cx), Did::Pass);
        }
    }
    home.recently_closed = 0;
    let part = Sessions::default();
    assert_eq!(part.head(&home, &cx(60)), None);
    assert!(part.lines(&home, &cx(60)).is_empty());
}

// [sessions.count] [sessions.reopen]
#[test]
fn reopening_the_last_session_closes_the_closed_list() {
    for width in [40, 60, 80, 240] {
        let cx = Cx {
            tiles: width == 240,
            room: Some(20),
            ..cx(width)
        };
        for tap in [false, true] {
            let mut home = Home::empty();
            home.recently_closed = 1;
            let mut part = Sessions::default();
            part.tap(&Tap("list".into()), &home, &cx);
            assert_eq!(part.wants(&home, &cx), Some(closed("")));
            answer(&mut part, &home, "", &[("s0", "Build")]);
            if cx.tiles {
                part.go_to("s0", &home, &cx);
            }
            let did = if tap {
                part.tap(&Tap("open s0".into()), &home, &cx)
            } else {
                part.key(Key::plain(Code::Enter), &home, &cx)
            };
            let request = asks(&did).unwrap();
            assert!(matches!(request, HomeRequest::Open { session, .. } if session == "s0"));
            if tap {
                part.reply_to(request, HomeReply::Done, &home, &cx);
            }
            assert!(part.open(), "the feed still shows no open session");
            home.recently_closed = 0;
            let mut session = busy().sessions.remove(0);
            session.state = SessionState::Done;
            home.sessions.push(session);
            part.changed(&home, &cx);
            if !tap {
                part.reply_to(request, HomeReply::Done, &home, &cx);
            }
            assert!(!part.open());
            let rows = if cx.tiles {
                let wall = part.tiles(&home, &cx);
                assert_eq!(wall.groups[0].items, ["s0"]);
                wall.field
            } else {
                part.lines(&home, &cx)
            };
            let head = head(&part, &home, width);
            assert!(head.contains("1 idle"), "{head}");
            assert!(!rows.iter().any(|row| row.key == "find"));
        }
    }
}

// [screen.letters] [sessions.count]
#[test]
fn a_reopened_session_leaves_another_search_alone() {
    let mut home = Home::empty();
    home.recently_closed = 1;
    let mut next = Home::empty();
    next.sessions.push(busy().sessions.remove(0));
    let search = || {
        let mut part = opened(&home);
        answer(&mut part, &home, "", &[("s0", "Build")]);
        part
    };
    // Somebody else reopens it while this search is still empty.
    let mut part = search();
    part.changed(&next, &cx(75));
    assert!(part.open());

    let mut part = search();
    let did = press(&mut part, &home, &[Code::Enter]);
    let no = HomeReply::Refused {
        why: vapor_proto::home::Refusal::Failed,
        say: "Rex is away.".into(),
    };
    part.reply_to(asks(&did).unwrap(), no, &home, &cx(75));
    part.changed(&next, &cx(75));
    assert!(part.open());

    let mut part = search();
    press(&mut part, &home, &[Code::Enter]);
    part.paste("test", &home, &cx(75));
    part.changed(&next, &cx(75));
    assert!(part.open());
    assert_eq!(part.field.text(), "test");

    let mut part = opened(&home);
    answer(&mut part, &home, "", &[("s0", "Build"), ("older", "Older")]);
    part.tap(&Tap("open s0".into()), &home, &cx(75));
    part.changed(&next, &cx(75));
    assert!(part.open());
    assert_eq!(titles(&part, &next), ["Older"]);
}

// [sessions.count]
#[test]
fn the_heading_counts_the_sessions_and_opens_the_whole_list() {
    let mut home = busy();
    let mut part = Sessions::default();
    let counts = "◎ Sessions · 4 need you · 3 idle · 5 working  F6 Replies · / find";
    assert_eq!(head(&part, &home, 75), counts);
    assert_eq!(part.wants(&home, &cx(75)), None);
    // The daemon looks for closed sessions while the open ones are on screen.
    press(&mut part, &home, &[Code::Enter]);
    assert_eq!(part.wants(&home, &cx(75)), Some(closed("")));
    assert_eq!(part.wants(&home, &cx(75)), None);
    assert!(part.open());

    // It counts the sessions in Rex. The row for the others says how many they are.
    home.sessions.retain(|s| s.place == Place::Elsewhere);
    let shut = Sessions::default();
    let none = "◎ Sessions  F6 Replies · / find";
    assert_eq!(head(&shut, &home, 75), none);
    home.sessions.clear();
    home.recently_closed = 0;
    assert!(shut.head(&home, &cx(75)).is_none());
    // An open list stays open, so that the person can still look at the closed ones.
    assert_eq!(head(&part, &home, 75), "◎ Sessions");
}

// [sessions.count] [screen.widths]
#[test]
fn the_counts_stay_when_there_is_no_room_for_the_words_beside_them() {
    let home = busy();
    let part = Sessions::default();
    for width in [26, 33, 40, 50, 54, 60, 80] {
        let title = head(&part, &home, width);
        for number in ["4", "3", "5"] {
            assert!(title.contains(number), "{title}");
        }
        // [queue.unsure] A session can need the person without asking a question.
        assert!(
            title.contains("!4") || title.contains("4 need you"),
            "{title}"
        );
        assert!(title.width() <= usize::from(width), "{width}: {title}");
    }
}

// [sessions.count]
#[test]
fn the_full_list_keeps_the_same_order_across_rex_layout_updates() {
    let mut home = busy();
    let mut part = opened(&home);
    let before = titles(&part, &home);
    assert_eq!(before.len(), 12);
    assert_eq!(before[0], "Rotate the signing keys");
    assert_eq!(before[4], "Fix the pricing table on phones");
    assert_eq!(before[7], "Cut the cold start time");
    home.groups.swap(0, 1);
    let (left, right) = home.sessions.split_at_mut(8);
    std::mem::swap(&mut left[7].place, &mut right[0].place);
    part.changed(&home, &cx(75));
    assert_eq!(titles(&part, &home), before);
    let screen = draw(&part, &home, 75);
    assert!(
        screen.starts_with("❯Find in titles and chapters\n>! Rotate"),
        "{screen}"
    );
}

// [prompt.newest]
#[test]
fn a_changed_launch_names_the_actual_model_effort_and_login() {
    let mut home = busy();
    let row = &mut home.sessions[0];
    row.client = vapor_proto::home::Client::Codex;
    row.family = Some(vapor_proto::home::Family::Sol);
    row.login = Some("codex-a".into());
    row.title = "Build".into();
    row.launch = Some(vapor_proto::dispatch::Launched {
        client: vapor_proto::home::Client::Codex,
        model: "gpt-6-sol".into(),
        effort: Some(vapor_proto::home::Effort::High),
        changed: true,
    });
    let mut part = opened(&home);
    part.go_to("s0", &home, &cx(75));
    for width in [40, 60, 80] {
        let Foot { left, right } = part.foot(&home, &cx(width));
        let foot = fit::line(left, right, width).text();
        assert!(
            foot.contains("Cdx·coa · Sol") && foot.contains("high"),
            "{foot}"
        );
    }
}

// [sessions.count]
#[test]
fn reviewing_a_turn_does_not_make_an_idle_session_done() {
    let mut home = busy();
    let id = home.sessions[5].id.clone();
    let part = Sessions {
        at: Item::Session(id.clone()),
        ..Sessions::default()
    };
    let says = |home: &Home| {
        let Foot { left, right } = part.foot(home, &cx(75));
        let rows = part.lines(
            home,
            &Cx {
                room: Some(40),
                ..cx(75)
            },
        );
        let row = rows.iter().find(|line| line.key == id).unwrap();
        (row.text(), fit::line(left, right, 75).text())
    };
    let (row, foot) = says(&home);
    assert!(row.starts_with("○ Draft the 2.4") && foot.starts_with("idle · "));
    home.needs.push(vapor_proto::home::Need {
        kind: vapor_proto::home::NeedKind::Review,
        session: Some(id.clone()),
        ..home.needs[0].clone()
    });
    let (row, foot) = says(&home);
    assert!(row.starts_with("○ Draft the 2.4"), "{row}");
    assert!(foot.starts_with("idle, not looked at · "), "{foot}");
}

// [screen.foot]
#[test]
fn the_last_row_names_the_release_that_runs() {
    let mut home = busy();
    let foot = |home: &Home| {
        let part = Sessions {
            at: Item::Session("s0".into()),
            ..Sessions::default()
        };
        let Foot { left, right } = part.foot(home, &cx(90));
        fit::line(left, right, 90).text()
    };
    assert!(foot(&home).contains(" · Opus high · "), "{}", foot(&home));
    home.sessions[0].launch = Some(vapor_proto::dispatch::Launched {
        client: vapor_proto::home::Client::Claude,
        model: "claude-opus-5-6".into(),
        effort: Some(vapor_proto::home::Effort::High),
        changed: false,
    });
    // A release has its number even before the catalog arrives.
    let id = " · Opus 5.6 high · ";
    for row in &mut home.models {
        row.models.retain(|model| model.release.is_none());
    }
    assert!(foot(&home).contains(id), "{}", foot(&home));
    let model = &mut home.models[0].models[0];
    model.release = Some("claude-opus-5-6".into());
    model.name = Some("Opus 5.6".into());
    assert!(
        foot(&home).contains(" · Opus 5.6 high · "),
        "{}",
        foot(&home)
    );
}

// [screen.widths]
#[test]
fn the_last_row_has_the_title_that_its_own_row_cuts() {
    let home = busy();
    let foot = |id: &str, beside, width| {
        let part = Sessions {
            at: Item::Session(id.into()),
            ..Sessions::default()
        };
        let cx = Cx {
            room: Some(40),
            beside,
            ..cx(width)
        };
        let Foot { left, right } = part.foot(&home, &cx);
        fit::line(left, right, width).text()
    };
    let whole = "working · Cld·clb · Opus high  Enter details";
    assert_eq!(foot("s0", None, 50), whole);
    let cut = "Split billing into its own service  Enter details";
    assert_eq!(foot("s7", None, 50), cut);
    let wide = "working · Cld·clb · Fable max with Ultra · main  Enter details";
    assert_eq!(foot("s7", None, 75), wide);
    // The preview has it, too.
    let beside = "working · Cld·clb · Fable ultra  Enter details";
    assert_eq!(foot("s7", Some((44, 37)), 50), beside);
}

// [sessions.chapters]
#[test]
fn the_last_row_says_what_a_chapter_is_about() {
    let mut home = busy();
    let foot = |home: &Home, width| {
        let part = Sessions {
            at: Item::Chapter("s0".into(), 4),
            told: ["s0".to_string()].into(),
            ..Sessions::default()
        };
        let cx = Cx {
            room: Some(40),
            ..cx(width)
        };
        let Foot { left, right } = part.foot(home, &cx);
        fit::line(left, right, width).text()
    };
    let about = "The retry starts before the lock is released.";
    assert_eq!(foot(&home, 75), format!("{about}  Enter details"));
    // Its row has only the title here, so the words stay as long as they fit.
    assert_eq!(foot(&home, 50), format!("{about}  ↵"));
    assert_eq!(foot(&home, 30), "The retry starts before th…  ↵");
    for chapter in &mut home.chapters {
        chapter.summary.clear();
    }
    assert_eq!(foot(&home, 50), "Fix the race  Enter details");
}

// [screen.widths]
#[test]
fn session_rows_leave_login_and_model_for_the_selected_session() {
    let mut home = busy();
    home.sessions[10].effort = Some(vapor_proto::home::Effort::Ultra);
    let part = Sessions {
        at: Item::Session("s7".into()),
        ..Sessions::default()
    };
    for width in [40, 50, 60, 80] {
        for beside in [None, Some((44, 37))] {
            let cx = Cx {
                room: Some(40),
                beside,
                ..cx(width)
            };
            let rows = part.lines(&home, &cx);
            for (id, client, age) in [("s7", "Cld", "1m"), ("s10", "Cdx", "6m")] {
                let row = rows.iter().find(|line| line.key == id).unwrap().text();
                assert!(row.contains(client) && row.ends_with(age), "{width}: {row}");
                for label in ["clb", "coa", "Fable", "Sol", "ultra"] {
                    assert!(!row.contains(label), "{width}: {row}");
                }
            }
        }
    }
    let Foot { left, right } = part.foot(&home, &cx(90));
    let foot = fit::line(left, right, 90).text();
    assert!(foot.contains("clb · Fable max with Ultra · "), "{foot}");
}

// [screen.widths]
#[test]
fn the_mark_of_a_client_takes_the_place_of_its_letters() {
    let home = busy();
    for (pictures, mark) in [(true, "(Claude)"), (false, "Cld")] {
        for width in [40, 46, 68] {
            let cx = Cx {
                room: Some(40),
                pictures,
                ..cx(width)
            };
            let rows = Sessions::default().lines(&home, &cx);
            let row = rows.iter().find(|line| line.key == "s7").unwrap().text();
            assert!(row.ends_with(&format!("{mark}   1m")), "{width}: {row}");
        }
    }
}

// [sessions.reopen]
#[test]
fn an_interrupted_session_has_the_sign_of_one_that_can_go_on() {
    let mut home = busy();
    home.sessions[1].state = SessionState::Done;
    home.sessions[1].title = "Build".into();
    home.sessions[1].cut_off = true;
    let mut part = opened(&home);
    part.go_to("s1", &home, &cx(75));
    for width in [40, 60, 80] {
        assert!(draw(&part, &home, width).contains(">↺ Build"));
        home.sessions[1].state = SessionState::NeedsYou;
        assert!(draw(&part, &home, width).contains(">! Build"));
        home.sessions[1].state = SessionState::Done;
    }
    // The last row says what the sign means, and what Enter does.
    let Foot { left, right } = part.foot(&home, &cx(80));
    let foot = fit::line(left, right, 80).text();
    assert!(
        foot.starts_with("interrupted · ") && foot.ends_with("Enter go on"),
        "{foot}"
    );
    home.sessions[1].cut_off = false;
    assert!(draw(&part, &home, 40).contains(">○ Build"));
}

/// Second look at start-fixes. The line is for a session that runs something else than the
/// person chose.
#[test]
fn second_look_a_launch_that_changed_nothing_adds_no_line() {
    let mut home = busy();
    let part = opened(&home);
    let before = draw(&part, &home, 75);
    home.sessions[0].launch = Some(vapor_proto::dispatch::Launched {
        client: vapor_proto::home::Client::Claude,
        model: "claude-opus-5-6".into(),
        effort: Some(vapor_proto::home::Effort::High),
        changed: false,
    });
    assert_eq!(draw(&part, &home, 75), before);
}

#[test]
fn a_session_without_usage_says_when_it_returns() {
    let mut home = busy();
    let mut part = opened(&home);
    part.go_to("s0", &home, &cx(75));
    for (until, time, text) in [
        (
            Some(NOW + 1_800),
            "3:50p",
            "No usage left. It returns in 30m.",
        ),
        (Some(NOW - 1), "2m", "No usage left."),
        (None, "2m", "No usage left."),
    ] {
        home.sessions[0].state = SessionState::WaitingForUsage { until };
        part.changed(&home, &cx(75));
        let list = draw(&part, &home, 75);
        assert!(list.contains(&format!(" {time}\n   {text}\n")), "{list}");
        assert!(list.contains(">% Fix the flaky upload test"), "{list}");
    }
}

// [sessions.search]
#[test]
fn tab_and_old_tap_targets_do_not_change_the_list() {
    let home = busy();
    for mut part in [Sessions::default(), opened(&home)] {
        let before = titles(&part, &home);
        assert_eq!(before.len(), 12);
        let heading = head(&part, &home, 75);
        for key in [Key::plain(Code::Tab), SORT] {
            part.key(key, &home, &cx(75));
        }
        for tap in ["sort", "show 1", "show 2", "show 3"] {
            part.tap(&Tap(tap.into()), &home, &cx(75));
        }
        assert_eq!(head(&part, &home, 75), heading);
        assert_eq!(titles(&part, &home), before);
    }
}

// [sessions.search] [sessions.count]
#[test]
fn closed_history_has_a_way_back_even_if_empty() {
    let mut home = busy();
    home.sessions
        .retain(|session| session.state != SessionState::Closed);
    let mut part = opened(&home);
    part.tap(&Tap("head closed".into()), &home, &cx(75));
    assert!(draw(&part, &home, 75).ends_with("\n>Reading the closed sessions"));
    answer(&mut part, &home, "", &[]);
    assert!(draw(&part, &home, 75).ends_with("\n>No closed sessions."));
    let back = part.lines(&home, &cx(75)).pop().unwrap().tap.unwrap();
    part.tap(&back, &home, &cx(75));
    assert_eq!(part.show, Show::All);
    assert_eq!(titles(&part, &home).len(), 12);
    home.recently_closed = 0;
    part = opened(&home);
    answer(&mut part, &home, "", &[("old", "Old build")]);
    assert!(draw(&part, &home, 75).ends_with("↺ Closed sessions"));
    press(&mut part, &home, &[Code::End, Code::Enter]);
    assert_eq!(titles(&part, &home), ["Old build"]);
}

// [sessions.search]
#[test]
fn a_search_reads_titles_and_every_chapter() {
    let home = busy();
    let mut part = opened(&home);
    say(&mut part, &home, "lock");
    assert_eq!(part.wants(&home, &cx(75)), Some(closed("lock")));
    assert_eq!(
        titles(&part, &home),
        [
            "Fix the flaky upload test",
            "Draft the 2.4 release notes",
            "Make uploads resumable",
        ]
    );
    let found = "◎ Sessions · 2 open · 1 closed";
    assert_eq!(head(&part, &home, 75), found);
    assert_eq!(
        draw(&part, &home, 75),
        "❯lock
>● Fix the flaky upload test  Vapor Cld Opus high      2m
   Chapter 4 of 4, Fix the race. The retry starts before the lock is released.
 ○ Draft the 2.4 release notes  Vapor Cld Sonnet high   14m
   Chapter 2 of 2, Collect the fixes. Notes the new upload lock.
 ↺ Make uploads resumable  ops   Cld Opus high   3 Dec
   Chapter 5 of 5, Locking. One writer for each file."
    );
    // Esc empties the search, keeps the highlight, and then closes the list.
    press(&mut part, &home, &[Code::Down, Code::Esc]);
    assert_eq!(part.at, Item::Session("s5".into()));
    assert!(part.open() && !part.searches());
    press(&mut part, &home, &[Code::Esc]);
    assert!(!part.open());
}

// [sessions.search] [sessions.open] Feed changes can race a key. A later
// Enter must address the visible session, even if the text stayed identical.
#[test]
fn typing_follows_chapter_edits_hiding_and_replacement() {
    for width in [40, 60, 80] {
        let mut home = busy();
        home.sessions.truncate(2);
        let mut chapter = home.chapters[0].clone();
        chapter.session = home.sessions[0].id.clone();
        chapter.summary = "zebra".into();
        home.chapters = vec![chapter];
        let mut part = opened(&home);
        let cx = cx(width);
        say(&mut part, &home, "zebr");
        assert_eq!(part.at, Item::Session("s0".into()));
        home.chapters[0].summary = "horse".into();
        home.sessions[1].title = "zebra".into();
        part.changed(&home, &cx);
        part.key(Key::plain(Code::Char('a')), &home, &cx);
        assert_eq!(part.at, Item::Session("s1".into()));
        home.sessions[1].mission = Some("mission".into());
        part.changed(&home, &cx);
        assert!(part.found.is_empty());
        assert!(!draw(&part, &home, width).contains(">●"));
        let mut next = home.sessions.pop().unwrap();
        next.id = "replacement".into();
        next.mission = None;
        home.sessions.push(next);
        part.changed(&home, &cx);
        assert_eq!(part.at, Item::Session("replacement".into()));
        assert_eq!(
            part.key(Key::plain(Code::Enter), &home, &cx),
            Did::And(Then::Detail("replacement".into()))
        );
    }
}

// [sessions.search]
#[test]
fn the_best_match_comes_first_whether_it_is_open_or_closed() {
    let mut home = busy();
    home.sessions.truncate(2);
    home.sessions[0].title = "Unlock it".into();
    home.sessions[1].title = "Unlock the store".into();
    home.chapters.clear();
    let mut part = opened(&home);
    say(&mut part, &home, "lock");
    assert_eq!(titles(&part, &home), ["Unlock it", "Unlock the store"]);
    assert_eq!(part.at, Item::Session("s0".into()));
    // The closed one fits better than both. The highlight goes to it, as it does while
    // someone types.
    answer(&mut part, &home, "lock", &[("old", "Lock it")]);
    assert_eq!(
        titles(&part, &home),
        ["Lock it", "Unlock it", "Unlock the store"]
    );
    assert_eq!(part.at, Item::Session("old".into()));

    // Someone chose another one meanwhile, so the highlight stays there.
    let mut part = opened(&home);
    say(&mut part, &home, "lock");
    press(&mut part, &home, &[Code::Down]);
    answer(&mut part, &home, "lock", &[("old", "Lock it")]);
    assert_eq!(part.at, Item::Session("s1".into()));
    // The order is the search's own, so nothing offers another one, and nobody changes it.
    part.key(SORT, &home, &cx(75));
    assert_eq!(part.at, Item::Session("s1".into()));
    let found = "◎ Sessions · 2 open · 1 closed";
    assert_eq!(head(&part, &home, 75), found);
}

#[test]
fn a_search_has_found_nothing_once_the_daemon_has_looked_too() {
    let mut home = busy();
    let mut part = opened(&home);
    let count = |part: &Sessions, home: &Home| part.results(home);
    say(&mut part, &home, "zebra");
    assert_eq!(count(&part, &home), "0 open");
    answer(&mut part, &home, "zebr", &[]);
    assert_eq!(count(&part, &home), "0 open");
    answer(&mut part, &home, "zebra", &[]);
    assert_eq!(count(&part, &home), "nothing found");
    answer(&mut part, &home, "zebra", &[("old", "Feed the zebra")]);
    assert_eq!(count(&part, &home), "1 closed");
    home.sessions[0].title = "Paint the zebra".into();
    part.changed(&home, &cx(75));
    assert_eq!(count(&part, &home), "1 open · 1 closed");
}

#[test]
fn a_full_answer_says_that_there_may_be_more() {
    let mut home = busy();
    home.sessions
        .retain(|session| session.state != SessionState::Closed);
    let mut part = opened(&home);
    let ids: Vec<_> = (0..CLOSED).map(|n| format!("old {n}")).collect();
    let found: Vec<_> = ids.iter().map(|id| (&**id, "Feed the zebra")).collect();
    answer(&mut part, &home, "", &found);
    say(&mut part, &home, "zebra");
    assert_eq!(part.results(&home), "50+ closed");
    part.show = Show::Closed;
    assert_eq!(part.results(&home), "50+ closed");
}

#[test]
fn the_chat_of_an_archived_mission_is_among_the_closed_sessions() {
    let mut home = busy();
    let mut chat = home.session("m0-chat").unwrap().clone();
    (chat.state, chat.place) = (SessionState::Closed, Place::Nowhere);
    home.sessions.retain(|session| session.id != chat.id);
    let mut part = opened(&home);
    say(&mut part, &home, "test suite");
    let reply = HomeReply::Found {
        sessions: vec![chat],
        chapters: Vec::new(),
    };
    part.reply_to(&closed("test suite"), reply, &home, &cx(75));
    // The missions show it themselves until it is archived.
    assert_eq!(titles(&part, &home), [""; 0]);
    home.missions[0].state = MissionState::Archived;
    part.changed(&home, &cx(75));
    assert_eq!(titles(&part, &home), ["Keep the test suite green"]);
}

#[test]
fn enter_opens_the_details_including_sessions_outside_rex() {
    let mut home = busy();
    let mut part = opened(&home);
    let did = press(&mut part, &home, &[Code::Enter]);
    assert_eq!(did, Did::And(Then::Detail("s1".into())));
    part.at = Item::Session("s12".into());
    part.outside_open = true;
    let did = press(&mut part, &home, &[Code::Enter]);
    assert_eq!(did, Did::And(Then::Detail("s12".into())));

    // The rows move, and the highlight stays on its session.
    let mut part = opened(&home);
    press(&mut part, &home, &[Code::Down]);
    home.sessions[1].place = Place::Nowhere;
    home.sessions[1].state = SessionState::Closed;
    part.changed(&home, &cx(75));
    assert_eq!(part.at, Item::Session("s2".into()));
}

#[test]
fn chapters_open_under_their_session() {
    let home = busy();
    let mut part = opened(&home);
    part.go_to("s0", &home, &cx(75));
    press(&mut part, &home, &[Code::Right]);
    let chapters = part.items(&home, &cx(75)).into_iter();
    let chapters: Vec<_> = chapters
        .filter(|item| matches!(item, Item::Chapter(..)))
        .collect();
    let of = |n| Item::Chapter("s0".into(), n);
    assert_eq!(chapters, [of(4), of(3), of(2), of(1)]);
    let list = draw(&part, &home, 75);
    let rows = "
   4  Fix the race          The retry starts before the lock is released.
   3  Reproduce it          Fails 3 times in 50 with two uploads.
   2  Read the queue code   One worker owns the lock, two can retry.
   1  Set up the branch     Tests pass on a fresh checkout.
 Outside Rex";
    assert!(list.contains(rows), "{list}");
    // Without room beside the titles, each summary stands under its own.
    for (width, rows) in [
        (
            63,
            "
   3  Reproduce it
      Fails 3 times in 50 with two uploads.\n",
        ),
        (
            37,
            "
   3  Reproduce it
      Fails 3 times in 50 with two
      uploads.\n",
        ),
    ] {
        let list = draw(&part, &home, width);
        assert!(list.contains(rows), "{list}");
    }
    // Titles take up to half of a wide pane.
    let mut long = home.clone();
    long.chapters[1].title = "Read the queue code and the worker that owns it".into();
    let list = draw(&part, &long, 75);
    let row = "
   2  Read the queue code and the worker…   One worker owns the lock, two\n";
    assert!(list.contains(row), "{list}");
    press(&mut part, &home, &[Code::Down, Code::Down]);
    assert_eq!(part.at, of(3));
    press(&mut part, &home, &[Code::Left]);
    assert_eq!(part.at, Item::Session("s0".into()));
    assert!(part.told.is_empty());
    let did = press(&mut part, &home, &[Code::Home, Code::Right]);
    assert_eq!(did, Did::Done);
    assert!(part.told.contains("s1"));
    press(&mut part, &home, &[Code::Left]);
    let wide = Cx {
        beside: Some((60, 24)),
        ..cx(75)
    };
    let did = part.key(Key::plain(Code::Right), &home, &wide);
    assert!(matches!(did, Did::And(Then::Say(_))));
}

// [sessions.chapters] [screen.tap]
#[test]
fn a_tap_on_the_sign_opens_the_chapters_and_a_second_one_closes_them() {
    let mut home = busy();
    // Among the other parts, and as the whole list.
    let short = Cx {
        room: Some(20),
        ..cx(75)
    };
    for (mut part, cx) in [(Sessions::default(), short), (opened(&home), cx(75))] {
        let sign = |part: &Sessions, id: &str| {
            let mut lines = part.lines(&home, &cx).into_iter();
            let row = lines.find(|line| line.key == id).unwrap();
            match &row.left[0] {
                Piece::Text { tap, .. } => tap.clone().unwrap(),
                other => panic!("{other:?}"),
            }
        };
        let tap = sign(&part, "s0");
        assert_eq!(part.tap(&tap, &home, &cx), Did::Done);
        let lines = part.lines(&home, &cx).into_iter();
        let keys: Vec<_> = lines.map(|line| line.key).collect();
        assert!(keys.contains(&"s0/4".to_string()), "{keys:?}");
        part.tap(&tap, &home, &cx);
        assert!(part.told.is_empty());
        assert_eq!(part.at, Item::Session("s0".into()));
        // A narrow pane can request live words before the first chapter.
        let tap = sign(&part, "s1");
        assert_eq!(part.tap(&tap, &home, &cx), Did::Done);
        assert!(part.told.contains("s1"));
        part.tap(&tap, &home, &cx);
        assert!(part.told.is_empty());
        let wide = Cx {
            beside: Some((60, 24)),
            ..cx
        };
        assert_eq!(part.tap(&tap, &home, &wide), open(&home, "s1"));
    }

    // The preview can lead to one in a folded group.
    let mut part = opened(&home);
    let mut outside = home.sessions.iter().filter(|s| s.place == Place::Elsewhere);
    let id = outside.next().unwrap().id.clone();
    home.chapters[0].session.clone_from(&id);
    assert!(!titles(&part, &home).contains(&home.session(&id).unwrap().title));
    part.tap(&Tap(format!("chapters {id}")), &home, &cx(75));
    assert_eq!(part.at, Item::Session(id));
    assert!(draw(&part, &home, 75).contains("   1  Set up the branch"));
}

#[test]
fn a_session_that_closes_is_looked_up_again() {
    let mut home = busy();
    let mut part = opened(&home);
    assert_eq!(part.wants(&home, &cx(75)), Some(closed("")));
    let gone = home.sessions.remove(1);
    part.changed(&home, &cx(75));
    assert_eq!(part.wants(&home, &cx(75)), None);
    // The daemon says that the closed sessions changed, or what was written about them. The
    // next frame asks for them, and the answer brings this one back.
    home.closed = 7;
    part.changed(&home, &cx(75));
    let ask = part.wants(&home, &cx(75));
    assert_eq!(ask, Some(closed("")));
    let mut back = gone.clone();
    (back.state, back.place) = (SessionState::Closed, Place::Nowhere);
    let (sessions, chapters) = (vec![back], Vec::new());
    let reply = HomeReply::Found { sessions, chapters };
    part.reply_to(&ask.unwrap(), reply, &home, &cx(75));
    assert_eq!(part.closed.len(), 1);
    // Once it is open again, it isn't listed twice.
    home.sessions.push(gone);
    part.changed(&home, &cx(75));
    assert!(part.closed.is_empty());
}

thread_local! {
    pub(super) static LISTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TITLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// [sessions.search]
#[test]
fn a_search_edit_builds_the_list_only_once() {
    let home = busy();
    let mut part = opened(&home);
    say(&mut part, &home, "lock");
    press(&mut part, &home, &[Code::Down]);
    assert_ne!(part.index, 0);
    for code in [Code::Char(' '), Code::Backspace] {
        LISTS.set(0);
        press(&mut part, &home, &[code]);
        let shown = draw(&part, &home, 75);
        assert_eq!(LISTS.get(), 1);
        assert_eq!(part.index, 0);
        assert!(shown.contains(">● Fix the flaky upload test"), "{shown}");
    }
}

// [screen.fast]
#[test]
fn a_key_that_moves_the_highlight_writes_the_words_only_once() {
    let home = busy();
    let short = Cx {
        room: Some(20),
        ..cx(75)
    };
    for (mut part, cx) in [(Sessions::default(), short), (opened(&home), cx(75))] {
        for code in [Code::Right, Code::Down, Code::Down, Code::Up, Code::Left] {
            LISTS.set(0);
            part.key(Key::plain(code), &home, &cx);
            part.lines(&home, &cx);
            part.foot(&home, &cx);
            assert_eq!(LISTS.get(), 1, "{code:?}");
            // The rows without words are the same ones.
            let keys = |rows: Vec<Row>| -> Vec<_> {
                let keys = rows.into_iter();
                keys.map(|(item, line)| (item, line.key, line.marked))
                    .collect()
            };
            let places = keys(part.places(&home, &cx));
            assert_eq!(places, keys(part.rows(&home, &cx)));
        }
    }
}

// [screen.fast] [sessions.search]
#[test]
fn arrows_skip_title_layout_when_only_the_stops_matter() {
    let mut home = busy();
    home.sessions[0].title = "Check the upload worker after the retry on production".into();
    let mut part = opened(&home);
    for width in [37, 75] {
        let cx = cx(width);
        let drawn = part.rows(&home, &cx);
        let stops: Vec<_> = drawn.into_iter().filter_map(|(item, _)| item).collect();
        TITLES.set(0);
        assert_eq!(part.items(&home, &cx), stops);
        part.key(Key::plain(Code::Down), &home, &cx);
        assert_eq!(part.at, stops[part.index]);
        assert_eq!(TITLES.get(), 0, "navigating at {width} columns");
    }
}

// [sessions.search]
/// Run it by hand: `cargo test --release -p vapor-home a_letter -- --ignored --nocapture`.
/// The tests of `vapor_core::find` count the work instead, so they don't depend on a clock.
#[test]
#[ignore = "measures time"]
fn a_letter_takes_under_eight_milliseconds() {
    let mut home = busy();
    let (session, chapter) = (home.sessions[0].clone(), home.chapters[0].clone());
    let id = |n: u32| format!("session {}", n % 100);
    home.sessions = (0..100)
        .map(|n| Session {
            id: id(n),
            ..session.clone()
        })
        .collect();
    home.chapters = (0..1_500)
        .map(|n| Chapter {
            session: id(n),
            number: n / 100 + 1,
            summary: "Moved the retry behind the upload lock, so only one writes. ".repeat(4),
            ..chapter.clone()
        })
        .collect();
    let mut part = opened(&home);
    for letter in "one retry zebra".chars() {
        let start = std::time::Instant::now();
        press(&mut part, &home, &[Code::Char(letter)]);
        part.lines(&home, &cx(75));
        let took = start.elapsed();
        println!("{letter}: {took:?}");
        assert!(took.as_millis() < 8, "{letter} took {took:?}");
    }
}

// [screen.fast]
/// What an arrow key costs this list among 400 sessions, without the rest of the screen.
#[test]
#[ignore = "measures time"]
fn an_arrow_among_four_hundred_sessions_takes_under_eight_milliseconds() {
    let home = crate::sample::many(400);
    let lists = [
        ("short", Sessions::default(), Some(40)),
        ("whole", opened(&home), None),
    ];
    for (name, mut part, room) in lists {
        let cx = Cx { room, ..cx(75) };
        let start = std::time::Instant::now();
        for _ in 0..50 {
            part.key(Key::plain(Code::Down), &home, &cx);
            part.lines(&home, &cx);
            part.foot(&home, &cx);
        }
        let took = start.elapsed().as_secs_f64() * 1_000.0 / 50.0;
        println!("PERF_METRIC home_arrow_in_{name}_list_of_400_ms={took:.2}");
        assert!(took < 8.0, "{name}: {took}");
    }
}

proptest! {
    /// Any keys, at any width, leave the highlight on something that is shown.
    #[test]
    fn the_highlight_is_always_on_a_row(
        keys in prop::collection::vec(0_usize..18, 0..40),
        width in 0_u16..120,
        room in 0_u16..40,
    ) {
        let home = busy();
        let cx = |width| Cx { room: Some(room), ..cx(width) };
        let mut part = Sessions::default();
        part.changed(&home, &cx(width));
        for key in keys {
            let code = [
                Code::Enter, Code::Tab, Code::Esc, Code::Up, Code::Down, Code::Left,
                Code::Right, Code::Home, Code::End, Code::PageUp, Code::PageDown,
                Code::Backspace, Code::Char('l'), Code::Char('o'), Code::Char('x'),
                Code::Char(' '), Code::Char('t'), Code::Delete,
            ][key];
            part.key(Key::plain(code), &home, &cx(width));
            let items = part.items(&home, &cx(width));
            prop_assert_eq!(items.get(part.index), (!items.is_empty()).then_some(&part.at));
            let marked = part.lines(&home, &cx(width)).into_iter().filter(|l| l.marked);
            // The search field marks its row too, because it has the text cursor.
            prop_assert!(marked.count() <= 2);
        }
    }
}

#[test]
fn restoring_the_outside_group_ignores_the_old_sort_setting() {
    let home = busy();
    let mut part = opened(&home);
    let before = titles(&part, &home);
    part.restore(json!({"by_time": true, "turned": ["in vapor"]}));
    assert_eq!(titles(&part, &home), before);
    assert!(part.save().get("by_time").is_none());
    part.press_head(OUTSIDE, &home, &cx(75));
    let mut after = Sessions::default();
    after.restore(part.save());
    assert!(after.outside_open);
    after.restore(json!({"by_time": true, "turned": ["in vapor", "outside"]}));
    assert!(after.outside_open);
    after.restore(Value::Null);
    assert!(!after.outside_open);
}
