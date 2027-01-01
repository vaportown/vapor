// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::sample::{NOW, busy, rough};
use crate::view::{CellWidth, Head, Part, Then};
use proptest::prelude::*;
use vapor_proto::home::{HomeReply, HomeRequest, Place, Refusal, SessionState};

const FIND: Key = Key {
    ctrl: true,
    ..Key::plain(Code::Char('f'))
};

/// A tile of this many rows. The part that shows no tiles gets the same width.
fn cx(rows: u16) -> Cx {
    Cx {
        width: 49,
        rows,
        room: None,
        tall: false,
        foot: true,
        tiles: true,
        beside: Some((81, 90)),
        focused: true,
        now: NOW,
        utc_offset: 0,
        pictures: false,
    }
}

/// The pane after it became too narrow for tiles.
fn narrow() -> Cx {
    Cx {
        tiles: false,
        ..cx(30)
    }
}

/// The preview beside the tiles.
fn beside() -> Cx {
    Cx {
        width: 81,
        ..cx(90)
    }
}

/// The heading above the tiles, at the width of one of them.
fn heading(part: &Sessions, home: &Home) -> String {
    let head = part.head(home, &cx(0)).unwrap();
    text(&head.rows(49, false, false)).remove(0)
}

fn text(rows: &[Line]) -> Vec<String> {
    let row = |line: &Line| format!("{}{}", " ".repeat(line.indent.into()), line.text());
    let rows = rows.iter().map(|line| row(line).trim_end().to_owned());
    rows.collect()
}

/// The letters that stand out because a search found them.
fn bold(rows: &[Line]) -> Vec<&str> {
    let pieces = rows.iter().flat_map(|line| &line.left);
    let bold = pieces.filter_map(|piece| match piece {
        Piece::Text {
            text,
            tone: Tone::Match,
            ..
        } => Some(&**text),
        _ => None,
    });
    bold.collect()
}

fn press(part: &mut Sessions, home: &Home, code: Code) -> Did {
    part.key(Key::plain(code), home, &cx(0))
}

fn searching(home: &Home, words: &str) -> Sessions {
    let mut part = Sessions::default();
    assert_eq!(part.key(FIND, home, &cx(0)), Did::Done);
    for letter in words.chars() {
        assert_eq!(press(&mut part, home, Code::Char(letter)), Did::Done);
    }
    part
}

fn closed(words: &str) -> HomeRequest {
    HomeRequest::FindClosed {
        words: words.into(),
    }
}

#[test]
fn one_grid_places_project_neighbors_together_across_rex_groups() {
    let home = busy();
    let part = Sessions::default();
    let wall = part.tiles(&home, &cx(0));
    let counts = "◎ Sessions · 4 need you · 3 idle · 5 working";
    assert_eq!(
        (heading(&part, &home).as_str(), wall.field),
        (counts, vec![])
    );
    let groups = wall.groups.iter().map(|group| {
        let name = text(group.name.as_slice()).join("");
        (name, group.items.len(), group.list, group.last)
    });
    let is = |name: &str, count, list, last| (name.to_owned(), count, list, last);
    assert_eq!(
        groups.collect::<Vec<_>>(),
        [
            is("", 12, false, false),
            is("Outside Rex  1", 1, false, true),
            // The row that leads to the closed ones.
            is("", 1, true, true),
        ]
    );
    assert_eq!((wall.at, wall.low), (None, false));
    let mut empty = busy();
    empty.sessions.clear();
    empty.recently_closed = 0;
    assert_eq!(Sessions::default().tiles(&empty, &cx(0)), Tiles::default());
}

#[test]
fn a_search_shows_where_it_found_each_session() {
    let home = busy();
    let part = searching(&home, "");
    let counts = "◎ Sessions · 4 need you · 3 idle · 5 working";
    assert_eq!(heading(&part, &home), counts);
    let field = text(&part.tiles(&home, &cx(0)).field);
    assert_eq!(field, ["Find in titles and chapters"]);

    let mut part = searching(&home, "lock");
    let wall = part.tiles(&home, &cx(0));
    assert_eq!(heading(&part, &home), "◎ Sessions · 2 open · 1 closed");
    assert_eq!(text(&wall.field), ["lock"]);
    assert_eq!((wall.at.as_deref(), wall.low), (Some("s0"), true));
    let found: Vec<_> = wall.groups.iter().flat_map(|group| &group.items).collect();
    assert_eq!(found, ["s0", "s5", "s13"]);
    let first = part.tile("s0", &home, &cx(3));
    assert_eq!(
        text(&first),
        [
            "● Fix the flaky upload test  Vapor Cld 2m",
            "  Chapter 4 of 4, Fix the race. The retry starts",
            "  before the lock is released.",
        ]
    );
    assert_eq!(bold(&first), ["lock"]);
    assert_eq!(
        text(&part.tile("s13", &home, &cx(3))),
        [
            "↺ Make uploads resumable  ops Cld 3 Dec",
            "  Chapter 5 of 5, Locking. One writer for each",
            "  file.",
        ]
    );
    // The preview marks every place among the chapters, and nothing in the record.
    assert_eq!(
        bold(&part.preview("s0", &home, &beside())),
        ["lock", "lock"]
    );

    // Esc empties the search and then closes it, and the highlight stays. After that it
    // belongs to the loop.
    assert_eq!(press(&mut part, &home, Code::Esc), Did::Done);
    assert!(part.open() && !part.searches());
    assert_eq!(press(&mut part, &home, Code::Esc), Did::Done);
    let wall = part.tiles(&home, &cx(0));
    assert_eq!((wall.field.len(), wall.at.as_deref()), (0, Some("s0")));
    assert!(!part.open() && !wall.low);
    assert_eq!(press(&mut part, &home, Code::Esc), Did::Pass);
}

#[test]
fn the_chapter_that_a_search_found_is_in_view() {
    let mut home = busy();
    let old = home.chapters[3].clone();
    home.chapters.extend((5..60).map(|number| Chapter {
        number,
        title: "Try again".into(),
        ..old.clone()
    }));
    let part = searching(&home, "reproduce");
    let first = |rows: Vec<Line>| {
        let rows = text(&rows);
        let at = rows.iter().position(|row| row == "Chapters · 59");
        rows[at.unwrap() + 1].clone()
    };
    let found = first(part.preview("s0", &home, &beside()));
    assert_eq!(found, "  3  Reproduce it  1h");
    // The list has only the title of the chapter with the highlight.
    let part = Sessions::default();
    let marked = first(part.preview("s0/2", &home, &beside()));
    assert_eq!(marked, "  2  Read the queue code  1h");
    let newest = first(part.preview("s0", &home, &beside()));
    assert_eq!(newest, "  59  Try again  40m");
}

#[test]
fn a_letter_belongs_to_the_prompt_until_the_search_is_open() {
    let home = busy();
    let mut part = Sessions::default();
    for code in [Code::Char('l'), Code::Backspace, Code::Esc] {
        assert_eq!(press(&mut part, &home, code), Did::Pass);
    }
    part.tap(&Tap("find".into()), &home, &cx(0));
    assert_eq!(press(&mut part, &home, Code::Char('l')), Did::Done);
    assert!(part.searches());
}

#[test]
fn the_grid_keeps_its_order_across_tabs_and_shows_custom_groups() {
    let home = busy();
    let mut part = Sessions::default();
    for shift in [false, true] {
        part.key(
            Key {
                shift,
                ..Key::plain(Code::Tab)
            },
            &home,
            &cx(0),
        );
        let wall = part.tiles(&home, &cx(0));
        assert_eq!(
            wall.groups[0].items,
            [
                "s1", "s2", "s3", "s4", "s11", "s6", "s5", "s10", "s9", "s8", "s7", "s0"
            ]
        );
    }
    let rows = text(&part.tile("s7", &home, &cx(7)));
    assert_eq!(rows[0], "● Split billing into its own service  api Cld 1m");
}

#[test]
fn the_last_rows_show_the_sessions_outside_rex_and_the_closed_ones() {
    let home = busy();
    for tap in [false, true] {
        let act = |key: &str| {
            let mut part = Sessions::default();
            part.go_to(key, &home, &cx(0));
            assert_eq!(part.tiles(&home, &cx(0)).at.as_deref(), Some(key));
            if tap {
                let row = part.tile(key, &home, &cx(1)).pop();
                let tap = row.and_then(|row| row.tap);
                part.tap(&tap.unwrap_or(Tap(key.into())), &home, &cx(0));
            } else {
                press(&mut part, &home, Code::Enter);
            }
            part
        };
        // Those outside Rex unfold where they are, and the first one gets the highlight.
        let part = act("head outside");
        let wall = part.tiles(&home, &cx(0));
        assert_eq!((wall.groups.len(), wall.at.as_deref()), (3, Some("s12")));
        assert_eq!(
            (&*wall.groups[1].items, wall.groups[1].last),
            (&["s12".to_owned()][..], false)
        );

        let mut part = act(RECENT);
        let wall = part.tiles(&home, &cx(0));
        assert_eq!((wall.groups.len(), &wall.groups[0].name), (1, &None));
        assert_eq!(wall.groups[0].items, ["s13", "s14"]);
        press(&mut part, &home, Code::Esc);
        assert_eq!(part.tiles(&home, &cx(0)).groups.len(), 3);
    }
}

#[test]
fn enter_opens_the_details_of_a_tile() {
    let home = busy();
    let mut part = Sessions::default();
    part.go_to("s5", &home, &cx(0));
    let did = Did::And(Then::Detail("s5".into()));
    assert_eq!(press(&mut part, &home, Code::Enter), did);
    let tile = part.tile("s5", &home, &cx(15));
    assert_eq!(
        part.tap(tile.last().unwrap().tap.as_ref().unwrap(), &home, &cx(0)),
        did
    );
}

/// Whatever took a session out of view, Enter doesn't open it.
#[test]
fn enter_opens_only_what_is_in_view() {
    let mut home = busy();
    home.sessions.truncate(1);
    // Completing a turn keeps its tile available.
    let mut part = Sessions::default();
    part.go_to("s0", &home, &cx(0));
    home.sessions[0].state = SessionState::Done;
    part.changed(&home, &cx(0));
    assert_eq!(
        press(&mut part, &home, Code::Enter),
        Did::And(Then::Detail("s0".into()))
    );
    // Then its pane closes.
    let mut part = Sessions::default();
    part.go_to("s0", &home, &cx(0));
    home.sessions.clear();
    part.changed(&home, &cx(0));
    assert_eq!(press(&mut part, &home, Code::Enter), Did::Done);

    // The list folds the ones outside Rex, and a wide pane doesn't. So the first row has the
    // highlight, and Enter does what it says.
    let home = busy();
    let mut outside = home.sessions.iter().filter(|s| s.place == Place::Elsewhere);
    let mut part = searching(&home, "");
    part.go_to(&outside.next().unwrap().id, &home, &cx(0));
    let rows = part.lines(&home, &narrow());
    let marked: Vec<_> = rows
        .iter()
        .filter(|row| row.marked && row.key != "find")
        .collect();
    assert_eq!(
        marked.iter().map(|row| &*row.key).collect::<Vec<_>>(),
        ["s1"]
    );
    let did = part.key(Key::plain(Code::Enter), &home, &narrow());
    assert_eq!(did, Did::And(Then::Detail("s1".into())));
}

#[test]
fn the_closed_ones_are_asked_for_once_and_again_after_a_change() {
    let mut home = busy();
    let mut part = Sessions::default();
    // Nobody needs them while only their number is shown.
    assert_eq!(part.wants(&home, &cx(0)), None);
    part.tap(&Tap("head closed".into()), &home, &cx(0));
    assert_eq!(part.wants(&home, &cx(0)), Some(closed("")));
    assert_eq!(part.wants(&home, &cx(0)), None);

    // Without a daemon there is no answer. Nobody asked, so nobody reads why, and it isn't
    // asked again and again.
    let away = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Vapor's service isn't running.".into(),
    };
    let did = part.reply_to(&closed(""), away, &home, &cx(0));
    assert_eq!((did, part.wants(&home, &cx(0))), (Did::Done, None));
    part.changed(&home, &cx(0));
    assert_eq!(part.wants(&home, &cx(0)), Some(closed("")));

    // A session that closes moves to the closed ones, also while a search is open.
    let mut part = searching(&home, "flaky");
    assert_eq!(part.wants(&home, &cx(0)), Some(closed("flaky")));
    let mut gone = home.sessions.remove(0);
    home.closed = 7;
    part.changed(&home, &cx(0));
    assert_eq!(part.wants(&home, &cx(0)), Some(closed("flaky")));
    (gone.state, gone.place) = (SessionState::Closed, Place::Nowhere);
    let (sessions, chapters) = (vec![gone], Vec::new());
    let reply = HomeReply::Found { sessions, chapters };
    part.reply_to(&closed("flaky"), reply, &home, &cx(0));
    assert_eq!(part.wants(&home, &cx(0)), None);
    let wall = part.tiles(&home, &cx(0));
    assert_eq!(heading(&part, &home), "◎ Sessions · 1 closed");
    assert_eq!(wall.groups[0].items, ["s0"]);
}

#[test]
fn the_highlight_survives_another_width() {
    let home = busy();
    let mut part = Sessions::default();
    part.go_to("s5", &home, &cx(0));
    // The small pane shows only the heading, which the loop marks then.
    assert!(part.lines(&home, &narrow()).is_empty());
    // With the search open there is the whole list, and the next key goes on from there.
    let mut part = searching(&home, "");
    part.go_to("s5", &home, &cx(0));
    part.key(Key::plain(Code::Down), &home, &narrow());
    assert_eq!(part.at, Item::Session("s10".into()));
}

#[test]
fn a_chapter_in_the_list_shows_its_session_and_a_count_shows_nothing() {
    let home = busy();
    let part = Sessions::default();
    let whole = part.preview("s0", &home, &beside());
    assert!(whole.len() > 40);
    assert_eq!(part.preview("s0/3", &home, &beside()), whole);
    assert_eq!(part.looks_at("s0/3", &home), ["s0"]);
    for key in ["count", "head closed", "find", ""] {
        assert_eq!(part.preview(key, &home, &beside()), []);
        assert_eq!(part.preview_head(key, &home, &beside()), None);
        assert_eq!(part.looks_at(key, &home), [""; 0]);
    }
}

// [screen.widths]
#[test]
fn the_heading_above_the_preview_has_the_title_and_a_long_one_follows_in_full() {
    let mut home = busy();
    let part = Sessions::default();
    let above = |key, home: &Home| part.preview_head(key, home, &beside()).unwrap();
    let row = |head: Head| text(&head.rows(81, false, false)).concat();
    // A chapter stands under its session.
    let head = above("s0/3", &home);
    assert_eq!(head.tap, Some(Tap("open s0".into())));
    assert_eq!(row(head), "● Fix the flaky upload test  2m");
    let facts = "  Cld·clb · Opus high · 43% left  fix-upload-lock";
    assert_eq!(text(&part.preview("s0", &home, &beside()))[0], facts);

    home.sessions[0].title = "Fix the flaky upload test that fails when two workers hold the \
                              same lock on a slow disk in CI"
        .into();
    let cut = row(above("s0", &home));
    assert!(cut.starts_with("● Fix the flaky upload test that fails") && cut.ends_with("…  2m"));
    assert_eq!(
        text(&part.preview("s0", &home, &beside()))[..3],
        [
            "  Fix the flaky upload test that fails when two workers hold the same lock on a",
            "  slow disk in CI",
            facts,
        ]
    );
}

proptest! {
    /// Whatever someone types, on a day on which nothing fits.
    #[test]
    fn every_result_fits_into_its_tile(
        words in r"[a-zロック再鍵👩‍🚀/ ]{0,9}",
        width in 10_u16..70,
        rows in 1_u16..16,
        outside_open in any::<bool>(),
    ) {
        let home = rough();
        let cx = Cx { width, ..cx(rows) };
        let mut part = Sessions { outside_open, ..Sessions::default() };
        part.key(FIND, &home, &cx);
        part.paste(&words, &home, &cx);
        let wall = part.tiles(&home, &cx);
        prop_assert_eq!(wall.at.is_some(), part.searches() && !wall.groups.is_empty());
        for key in wall.groups.iter().flat_map(|group| &group.items) {
            let tile = part.tile(key, &home, &cx);
            prop_assert!((1..=usize::from(rows)).contains(&tile.len()));
            // The loop cuts a title and a step. The line that was found has to wrap.
            for line in tile.iter().skip(1).filter(|_| part.searches()) {
                let cells: usize = line.left.iter().map(Piece::width).sum();
                let cells = cells + usize::from(line.indent);
                prop_assert!(cells <= usize::from(width), "{:?}", line.text());
            }
        }
    }
}

// [screen.widths] [screen.tap] [sessions.search] [sessions.live]
#[test]
fn matching_prefixes_keep_their_endings_in_the_list_and_tiles() {
    let mut home = busy();
    home.sessions.truncate(2);
    home.needs.clear();
    home.recently_closed = 0;
    for (session, end) in home.sessions.iter_mut().zip(["staging", "production"]) {
        session.state = SessionState::Working;
        session.title = format!("Check the upload worker after the retry on {end}");
        session.summary = "Reading the queue".into();
        session.folder = "/src/uploads".into();
    }
    let mut part = Sessions::default();
    let small = Cx {
        width: 37,
        room: Some(6),
        beside: None,
        ..narrow()
    };
    let list = part.lines(&home, &small);
    for (id, end) in [("s0", "staging"), ("s1", "production")] {
        let tile = part.tile(id, &home, &cx(3));
        for lines in [&list, &tile] {
            let rows: Vec<_> = lines.iter().filter(|r| r.key == id).collect();
            assert!(
                rows[..2].iter().any(|r| r.text().contains("uploads")),
                "{:?}",
                text(lines)
            );
            assert!(rows[1].text().contains(end), "{:?}", text(lines));
            assert_eq!(rows[1].tap, Some(Tap(format!("open {id}"))));
            assert!(rows.iter().skip(1).all(|line| !line.marked));
        }
    }
    assert_eq!(part.key(Key::plain(Code::Down), &home, &small), Did::Done);
    assert_eq!(part.at, Item::Session("s0".into()));
    let part = searching(&home, "production");
    assert_eq!(bold(&part.tile("s1", &home, &cx(3))), ["production"]);
    assert_eq!(bold(&part.lines(&home, &small)), ["production"]);
}

// [sessions.live] [sessions.search] [sessions.count]
#[test]
fn activity_review_input_and_finish_agree_in_both_views() {
    use vapor_proto::home::{Live, Now, TurnEnd};
    let mut home = busy();
    home.sessions.truncate(1);
    home.needs.clear();
    home.recently_closed = 0;
    home.live = vec![Now {
        id: "s0".into(),
        live: vec![Live::Output {
            at: NOW - 3,
            count: 320,
        }],
    }];
    let part = Sessions::default();
    let wide = cx(3);
    let small = Cx {
        room: Some(5),
        ..narrow()
    };
    for (state, end, mark, message, count) in [
        (SessionState::Working, None, "●", "now", "1 working"),
        (
            SessionState::Done,
            Some(TurnEnd::Checking),
            "◌",
            "Checking whether to continue",
            "1 working",
        ),
        (
            SessionState::Done,
            Some(TurnEnd::Input),
            "↵",
            "Waiting for your input",
            "1 idle",
        ),
        (SessionState::Done, None, "○", "2m", "1 idle"),
    ] {
        let session = &mut home.sessions[0];
        session.state = state;
        session.turn_end = end;
        assert!(heading(&part, &home).contains(count));
        for lines in [part.lines(&home, &small), part.tile("s0", &home, &wide)] {
            let rows: Vec<_> = lines
                .iter()
                .filter(|row| row.key == "s0")
                .map(Line::text)
                .collect();
            assert!(rows[0].starts_with(mark), "{rows:?}");
            assert!(rows.join(" ").contains(message), "{rows:?}");
            if state == SessionState::Working {
                assert!(rows.join(" ").contains("/10s"), "{rows:?}");
            } else {
                assert!(!rows.join(" ").contains("/10s"), "{rows:?}");
            }
        }
    }
}

// [screen.widths] [sessions.search]
#[test]
fn project_color_survives_resizing_search_and_different_parent_folders() {
    let mut home = busy();
    let s = &mut home.sessions[0];
    s.folder = "/tmp/Lib-東京-render-worker".into();
    let (color, name) = tiles::project(s.folder_name().unwrap(), 12);
    assert!(name.width() <= 12 && name.ends_with("orker") && name.starts_with("Lib-"));
    s.folder = "/another/lib-東京-render-worker/".into();
    assert_eq!(tiles::project(s.folder_name().unwrap(), 12).0, color);
    s.folder = "/".into();
    assert!(s.folder_name().is_none());
    s.folder = "/src/api".into();
    let (tone, _) = tiles::project(s.folder_name().unwrap(), 12);
    let part = searching(&home, "upload");
    for lines in [part.lines(&home, &narrow()), part.tile("s0", &home, &cx(3))] {
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.right)
                .any(|piece| matches!(piece,
            Piece::Text {text, tone: t, ..} if text == "api" && *t == tone)),
            "{:?}",
            text(&lines)
        );
    }
}

// [sessions.live] [screen.widths]
#[test]
fn the_last_detail_row_explains_who_should_act() {
    let mut home = busy();
    home.sessions.truncate(2);
    home.recently_closed = 0;
    home.needs.clear();
    // The session waiting for input is the newer of two idle sessions.
    home.sessions[0].state = SessionState::Done;
    home.sessions[0].started = 0;
    home.sessions[0].title = "Start the build".into();
    home.sessions[1].title = "Package the app".into();
    home.sessions[1].state = SessionState::Done;
    home.sessions[1].turn_end = Some(vapor_proto::home::TurnEnd::Input);
    let small = Cx {
        width: 37,
        room: Some(3),
        ..narrow()
    };
    let rows = Sessions::default().lines(&home, &small);
    assert_eq!(rows.len(), 3);
    assert!(
        rows[2].text().contains("Waiting for your input"),
        "{rows:?}"
    );
}

// [sessions.open] [sessions.live]
#[test]
fn done_stays_visible_beside_idle_and_landing_sessions() {
    use vapor_proto::home::TurnEnd;
    let mut home = busy();
    home.sessions.truncate(3);
    home.needs.clear();
    home.live.clear();
    home.recently_closed = 0;
    for s in &mut home.sessions {
        s.state = SessionState::Done;
        s.turn_end = None;
    }
    home.sessions[0].place = Place::Nowhere;
    home.sessions[1].turn_end = Some(TurnEnd::Landing);
    home.sessions[1].summary = "#7 held for review".into();
    let mut part = Sessions::default();
    let small = Cx {
        room: Some(15),
        ..narrow()
    };
    let head = part.head(&home, &small).unwrap().rows(88, false, false)[0].text();
    assert!(head.contains("1 done · 1 idle · 1 landing"), "{head}");
    for rows in [part.lines(&home, &small), part.tile("s1", &home, &cx(3))] {
        let shown = text(&rows).join(" ");
        assert!(
            shown.contains("Landing") && shown.contains("#7 held"),
            "{shown}"
        );
    }
    let wall = part.tiles(&home, &cx(3));
    assert_eq!(wall.groups.len(), 1);
    assert_eq!(wall.groups[0].items, ["s0", "s2", "s1"]);
    assert!(text(&part.tile("s0", &home, &cx(3)))[0].contains("Done"));
    let order = ["s0", "s2", "s1"].map(|id| Item::Session(id.into()));
    assert_eq!(part.items(&home, &small), order);
    assert_eq!(part.key(Key::plain(Code::Tab), &home, &small), Did::Pass);
    assert_eq!(part.items(&home, &small), order);
    assert_eq!(
        part.key(Key::plain(Code::Enter), &home, &small),
        Did::And(Then::Detail("s0".into()))
    );
    home.sessions.truncate(1);
    part = Sessions::default();
    assert!(part.head(&home, &small).is_some());
    let rows = part.lines(&home, &small);
    let Piece::Text { tap: Some(tap), .. } = &rows[0].left[0] else {
        panic!("The Done sign needs a tap target");
    };
    assert_eq!(
        part.tap(tap, &home, &small),
        Did::And(Then::Detail("s0".into()))
    );
}

// [sessions.open]
#[test]
fn an_input_request_keeps_the_last_row_ahead_of_a_watch() {
    use vapor_proto::home::TurnEnd;
    let mut home = busy();
    home.sessions.truncate(2);
    home.needs.clear();
    home.live.clear();
    home.recently_closed = 0;
    for (s, end) in home
        .sessions
        .iter_mut()
        .zip([TurnEnd::Landing, TurnEnd::Input])
    {
        s.state = SessionState::Done;
        s.turn_end = Some(end);
        s.title = "Prepare".into();
    }
    let small = Cx {
        room: Some(3),
        ..narrow()
    };
    let rows = Sessions::default().lines(&home, &small);
    assert!(
        rows[1].key == "s1" && rows[1].text().contains("Waiting for your input"),
        "{rows:?}"
    );
}

// [sessions.chapters] [sessions.search]
#[test]
fn one_launch_folder_can_have_two_project_badges() {
    use vapor_proto::home::OurGroup;
    let mut home = busy();
    home.sessions.truncate(2);
    home.choices
        .folders
        .extend(["/src/studio".into(), "/src/lake.page".into()]);
    home.groups[0].name = OurGroup::Sessions.label();
    home.sessions[0].title = "Check Studio after the upgrade".into();
    home.sessions[1].title = "Check lake.page, including the index".into();
    assert_eq!(home.sessions[0].folder, home.sessions[1].folder);
    for width in [24, 27, 33, 37, 47] {
        let phone = Cx {
            width,
            room: Some(20),
            ..narrow()
        };
        let lines = Sessions::default().lines(&home, &phone);
        let badges = lines
            .iter()
            .flat_map(|row| &row.right)
            .filter(|p| {
                matches!(
                    p,
                    Piece::Text {
                        tone: Tone::Project(_),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(badges, 2, "{width} cells: {:?}", text(&lines));
        assert!(!text(&lines).join(" ").contains(&OurGroup::Sessions.label()));
    }
    let part = searching(&home, "check");
    for (id, name) in [("s0", "studio"), ("s1", "lake.page")] {
        for lines in [part.lines(&home, &narrow()), part.tile(id, &home, &cx(3))] {
            let labels: Vec<_> = lines
                .iter()
                .filter(|line| line.key == id)
                .flat_map(|line| &line.right)
                .filter_map(|piece| match piece {
                    Piece::Text {
                        text,
                        tone: Tone::Project(_),
                        ..
                    } => Some(text.to_lowercase()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels, [name], "{:?}", text(&lines));
            assert!(!text(&lines).join(" ").contains(&OurGroup::Sessions.label()));
        }
    }
}
