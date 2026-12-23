// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample::{NOW, busy, rough};
use crate::view::{Part, Then};
use proptest::prelude::*;
use vapor_proto::home::{HomeReply, HomeRequest, Place, Refusal, SessionState, Summaries};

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
        tiles: true,
        beside: Some((81, 90)),
        focused: true,
        now: NOW,
        utc_offset: 0,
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
fn every_session_stands_under_the_name_of_its_group() {
    let home = busy();
    let wall = Sessions::default().tiles(&home, &cx(0));
    assert_eq!(text(&wall.head), ["9 working / 3 done  Find   Rex order"]);
    let groups = wall.groups.iter().map(|group| {
        let name = text(group.name.as_slice()).join("");
        (name, group.items.len(), group.list, group.last)
    });
    let is = |name: &str, count, list, last| (name.to_owned(), count, list, last);
    assert_eq!(
        groups.collect::<Vec<_>>(),
        [
            is("Vapor", 7, false, false),
            is("api", 4, false, false),
            is("site", 1, false, false),
            is("Outside Rex  1", 1, false, true),
            is("Closed  2", 2, true, true),
        ]
    );
    assert_eq!((wall.at, wall.low), (None, false));
    let mut empty = busy();
    empty.sessions.clear();
    assert_eq!(Sessions::default().tiles(&empty, &cx(0)), Tiles::default());
}

#[test]
fn a_search_shows_where_it_found_each_session() {
    let home = busy();
    let part = searching(&home, "");
    let head = [
        "9 working / 3 done  Rex order",
        "Find in titles and chapters",
    ];
    assert_eq!(text(&part.tiles(&home, &cx(0)).head), head);

    let mut part = searching(&home, "lock");
    let wall = part.tiles(&home, &cx(0));
    assert_eq!(text(&wall.head), ["2 open / 1 closed", "lock"]);
    assert_eq!((wall.at.as_deref(), wall.low), (Some("s0"), true));
    let found: Vec<_> = wall.groups.iter().flat_map(|group| &group.items).collect();
    assert_eq!(found, ["s0", "s5", "s13"]);
    let first = part.tile("s0", &home, &cx(3));
    assert_eq!(
        text(&first),
        [
            "● Fix the flaky upload test  Vapor   2m",
            "  Chapter 4 of 4, Fix the race. The retry starts",
            "  before the lock is released.",
        ]
    );
    assert_eq!(bold(&first), ["lock"]);
    assert_eq!(
        text(&part.tile("s13", &home, &cx(3))),
        [
            "  Make uploads resumable  3 Dec",
            "  Chapter 5 of 5, Locking. One writer for each",
            "  file.",
        ]
    );
    // The preview marks every place among the chapters, and nothing in the record.
    assert_eq!(
        bold(&part.preview("s0", &home, &beside())),
        ["lock", "lock"]
    );

    // Esc ends all of it, and the highlight stays. After that it belongs to the loop.
    assert_eq!(press(&mut part, &home, Code::Esc), Did::Done);
    let wall = part.tiles(&home, &cx(0));
    assert_eq!((wall.head.len(), wall.at.as_deref()), (1, Some("s0")));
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
    let rows = text(&part.preview("s0", &home, &beside()));
    let at = rows.iter().position(|row| row.ends_with("Reproduce it"));
    assert_eq!(rows[at.unwrap() - 1], "  56 later");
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
fn a_filter_and_the_order_work_as_in_the_list() {
    let home = busy();
    let mut part = Sessions::default();
    let count = |part: &Sessions| text(&part.tiles(&home, &cx(0)).head)[0].clone();
    press(&mut part, &home, Code::Tab);
    assert_eq!(count(&part), "9 working  Rex order");
    part.tap(&Tap("show".into()), &home, &cx(0));
    assert_eq!(count(&part), "3 done  Rex order");
    press(&mut part, &home, Code::Esc);
    let sorts = Key {
        shift: true,
        ..Key::plain(Code::Tab)
    };
    part.key(sorts, &home, &cx(0));
    let wall = part.tiles(&home, &cx(0));
    assert_eq!(count(&part), "9 working / 3 done  Find   Last updated");
    assert_eq!(wall.groups[0].name, None);
    assert_eq!(wall.groups[0].items[..2], ["s4", "s7"]);
    // Each one names its group.
    let title = &text(&part.tile("s7", &home, &cx(7)))[0];
    assert_eq!(title, "● Split billing into its own service  api   1m");
}

#[test]
fn a_group_without_room_can_be_shown_alone() {
    let home = busy();
    for (key, count, ids) in [
        ("head closed", "2 closed", &["s13", "s14"][..]),
        ("head outside", "1 outside Rex", &["s12"][..]),
    ] {
        let mut part = Sessions::default();
        part.go_to(key, &home, &cx(0));
        assert_eq!(part.tiles(&home, &cx(0)).at.as_deref(), Some(key));
        let mut tapped = Sessions::default();
        tapped.tap(&Tap(key.into()), &home, &cx(0));
        press(&mut part, &home, Code::Enter);
        for part in [&mut part, &mut tapped] {
            let wall = part.tiles(&home, &cx(0));
            assert_eq!(text(&wall.head)[0], format!("{count}  Rex order"));
            assert_eq!(wall.groups.len(), 1);
            assert_eq!((&wall.groups[0].name, wall.groups[0].last), (&None, false));
            assert_eq!(wall.groups[0].items, ids);
            press(part, &home, Code::Tab);
            assert_eq!(part.tiles(&home, &cx(0)).groups.len(), 5);
        }
    }
}

#[test]
fn enter_opens_the_pane_of_a_tile() {
    let home = busy();
    let mut part = Sessions::default();
    part.go_to("s5", &home, &cx(0));
    let open = HomeRequest::Open {
        session: "s5".into(),
        from: None,
    };
    let did = Did::And(Then::Ask(open));
    assert_eq!(press(&mut part, &home, Code::Enter), did);
    let tile = part.tile("s5", &home, &cx(15));
    assert_eq!(part.tap(tile[9].tap.as_ref().unwrap(), &home, &cx(0)), did);
}

/// Whatever took a session out of view, Enter doesn't open it.
#[test]
fn enter_opens_only_what_is_in_view() {
    let mut home = busy();
    home.sessions.truncate(1);
    // The only one that works ends, under the filter for those.
    let mut part = Sessions::default();
    press(&mut part, &home, Code::Tab);
    part.go_to("s0", &home, &cx(0));
    home.sessions[0].state = SessionState::Done;
    part.changed(&home, &cx(0));
    assert_eq!(press(&mut part, &home, Code::Enter), Did::Done);
    // Then its pane closes.
    let mut part = Sessions::default();
    part.go_to("s0", &home, &cx(0));
    home.sessions.clear();
    part.changed(&home, &cx(0));
    assert_eq!(press(&mut part, &home, Code::Enter), Did::Done);

    // The list folds the ones outside Rex, and a wide pane doesn't.
    let home = busy();
    let mut outside = home.sessions.iter().filter(|s| s.place == Place::Elsewhere);
    let mut part = searching(&home, "");
    part.go_to(&outside.next().unwrap().id, &home, &cx(0));
    let did = part.key(Key::plain(Code::Enter), &home, &narrow());
    assert_eq!(did, Did::Done);
}

#[test]
fn the_closed_ones_are_asked_for_once_and_again_after_a_change() {
    let mut home = busy();
    let mut part = Sessions::default();
    // A small pane that shows only the count doesn't need them.
    assert_eq!(part.wants(&home, &narrow()), None);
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
    assert_eq!(text(&wall.head)[0], "1 closed");
    assert_eq!(wall.groups[0].items, ["s0"]);
}

#[test]
fn the_highlight_survives_another_width() {
    let home = busy();
    let mut part = Sessions::default();
    part.go_to("s5", &home, &cx(0));
    // The small pane shows only the count, so that has the highlight.
    let rows = part.lines(&home, &narrow());
    assert_eq!((rows.len(), rows[0].marked), (1, true));
    // With the search open there is the whole list, and the next key goes on from there.
    let mut part = searching(&home, "");
    part.go_to("s5", &home, &cx(0));
    part.key(Key::plain(Code::Down), &home, &narrow());
    assert_eq!(part.at, Item::Session("s6".into()));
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
        assert_eq!(part.looks_at(key, &home), [""; 0]);
    }
}

#[test]
fn a_yes_to_summaries_waits_until_its_meaning_was_in_view() {
    let mut home = busy();
    home.summaries = Summaries::NotAsked;
    let mut part = Sessions::default();
    let wall = part.tiles(&home, &cx(0));
    let offer = wall.groups.iter().find(|group| group.items == ["offer"]);
    assert!(offer.is_some_and(|group| !group.last));
    let tile = part.tile("offer", &home, &cx(7));
    assert_eq!(
        text(&tile),
        [
            "  Chapter summaries are off, so a search  Turn on",
            "  finds only titles.",
        ]
    );
    assert!(tile.iter().all(|line| line.more));
    let rows = part.preview("offer", &home, &beside());
    let (yes, means) = rows.split_last().unwrap();
    let words = text(means).join(" ");
    let words: Vec<_> = words.split_whitespace().collect();
    assert!(
        words
            .join(" ")
            .ends_with("at most 20 cents a day at API prices.")
    );
    let filled = means.iter().filter(|line| !line.left.is_empty());
    assert!(filled.clone().all(|line| line.asks) && filled.count() > 1);

    let on = Did::And(Then::Ask(HomeRequest::Summaries { on: true }));
    let Piece::Text { tap: Some(tap), .. } = &yes.left[0] else {
        panic!("{yes:?}");
    };
    // A tap on the tile only leads there.
    assert_eq!(
        part.tap(tile[0].tap.as_ref().unwrap(), &home, &cx(0)),
        Did::Done
    );
    assert_eq!(part.tiles(&home, &cx(0)).at.as_deref(), Some("offer"));
    assert_eq!(part.tap(tap, &home, &cx(0)), on);
    assert_eq!(press(&mut part, &home, Code::Enter), on);

    // Under a search the highlight comes to the offer by itself. The first Enter only opens
    // the preview, and from then on the loop waits until all of that was in view.
    home.summaries = Summaries::Off;
    let mut part = searching(&home, "zebra");
    let (sessions, chapters) = (Vec::new(), Vec::new());
    let reply = HomeReply::Found { sessions, chapters };
    part.reply_to(&closed("zebra"), reply, &home, &cx(0));
    assert_eq!(part.tiles(&home, &cx(0)).groups[0].items, ["offer"]);
    part.go_to("offer", &home, &cx(0));
    let waits = |part: &Sessions| part.tile("offer", &home, &cx(7))[0].more;
    assert!(!waits(&part) && part.preview("offer", &home, &beside()).is_empty());
    assert_eq!(press(&mut part, &home, Code::Enter), Did::Done);
    assert!(waits(&part) && part.searches());
    assert_eq!(part.preview("offer", &home, &beside()), rows);
}

proptest! {
    /// Whatever someone types, on a day on which nothing fits.
    #[test]
    fn every_result_fits_into_its_tile(
        words in r"[a-zロック再鍵👩‍🚀/ ]{0,9}",
        width in 10_u16..70,
        rows in 1_u16..16,
        by_time in any::<bool>(),
    ) {
        let home = rough();
        let cx = Cx { width, ..cx(rows) };
        let mut part = Sessions { by_time, ..Sessions::default() };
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
