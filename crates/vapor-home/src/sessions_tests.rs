// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample::{NOW, busy};
use proptest::prelude::*;

fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 20,
        focused: true,
        now: NOW,
        utc_offset: 0,
    }
}

fn draw(part: &Sessions, home: &Home, width: u16) -> String {
    let lines = part.lines(home, &cx(width));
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
    let items = part.items(home, &cx(75)).into_iter();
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

#[test]
fn the_count_opens_the_list() {
    let mut home = busy();
    let mut part = Sessions::default();
    assert_eq!(draw(&part, &home, 75), ">9 working / 3 done");
    // The daemon looks for closed sessions while the open ones are on screen.
    let did = press(&mut part, &home, &[Code::Enter]);
    let words = String::new();
    assert_eq!(asks(&did), Some(&HomeRequest::FindClosed { words }));
    assert!(part.open());

    home.sessions.retain(|s| s.place == Place::Elsewhere);
    let part = Sessions::default();
    assert_eq!(draw(&part, &home, 75), ">1 outside Rex");
    home.sessions.clear();
    assert_eq!(part.lines(&home, &cx(75)), []);
}

#[test]
fn the_filter_shows_the_working_the_done_and_the_closed_ones() {
    let home = busy();
    let mut part = opened(&home);
    let first = |part: &Sessions| part.lines(&home, &cx(75))[0].left[0].clone();
    let is = |text: &str| Piece::tap(Tone::Text, text, "show");
    assert_eq!(first(&part), is("9 working / 3 done"));
    press(&mut part, &home, &[Code::Tab]);
    assert_eq!(first(&part), is("9 working"));
    // The filter reaches the one outside Rex, which the count leaves out.
    assert_eq!(titles(&part, &home).len(), 10);
    press(&mut part, &home, &[Code::Tab]);
    assert_eq!(first(&part), is("3 done"));
    assert_eq!(titles(&part, &home).len(), 3);
    press(&mut part, &home, &[Code::Tab]);
    assert_eq!(first(&part), is("2 closed"));
    assert_eq!(titles(&part, &home).len(), 2);
    press(&mut part, &home, &[Code::Tab]);
    assert_eq!(first(&part), is("9 working / 3 done"));
}

#[test]
fn a_search_reads_titles_and_every_chapter() {
    let home = busy();
    let mut part = opened(&home);
    let did = say(&mut part, &home, "lock");
    let words = "lock".to_owned();
    assert_eq!(asks(&did), Some(&HomeRequest::FindClosed { words }));
    assert_eq!(
        titles(&part, &home),
        [
            "Fix the flaky upload test",
            "Draft the 2.4 release notes",
            "Make uploads resumable",
        ]
    );
    assert_eq!(part.at, Item::Session("s0".into()));
    // Esc empties the search, keeps the highlight, and then closes the list.
    press(&mut part, &home, &[Code::Down, Code::Esc]);
    assert_eq!(part.at, Item::Session("s5".into()));
    assert!(part.open() && !part.searches());
    press(&mut part, &home, &[Code::Esc]);
    assert!(!part.open());
}

#[test]
fn enter_opens_the_pane() {
    let mut home = busy();
    let mut part = opened(&home);
    let open = |id: &str| HomeRequest::Open {
        session: id.into(),
        from: None,
    };
    let did = press(&mut part, &home, &[Code::Down, Code::Enter]);
    assert_eq!(asks(&did), Some(&open("s1")));
    // No pane shows this one, so the line says where it runs.
    part.at = Item::Session("s12".into());
    part.show = Show::Working;
    let did = press(&mut part, &home, &[Code::Enter]);
    let words = "This session runs outside Rex, in /src/ops.".to_owned();
    assert_eq!(did, Did::And(Then::Say(words)));

    // The rows move, and the highlight stays on its session.
    let mut part = opened(&home);
    press(&mut part, &home, &[Code::Down]);
    home.sessions[0].place = Place::Nowhere;
    home.sessions[0].state = SessionState::Closed;
    part.changed(&home, &cx(75));
    assert_eq!(part.at, Item::Session("s1".into()));
}

#[test]
fn chapters_open_under_their_session() {
    let home = busy();
    let mut part = opened(&home);
    press(&mut part, &home, &[Code::Right]);
    let chapters = part.items(&home, &cx(75)).into_iter();
    let chapters: Vec<_> = chapters
        .filter(|item| matches!(item, Item::Chapter(..)))
        .collect();
    let of = |n| Item::Chapter("s0".into(), n);
    assert_eq!(chapters, [of(4), of(3), of(2), of(1)]);
    press(&mut part, &home, &[Code::Down, Code::Down]);
    assert_eq!(part.at, of(3));
    press(&mut part, &home, &[Code::Left]);
    assert_eq!(part.at, Item::Session("s0".into()));
    assert!(part.told.is_empty());
    let did = press(&mut part, &home, &[Code::Down, Code::Right]);
    assert!(matches!(did, Did::And(Then::Say(_))));
}

#[test]
fn a_yes_to_summaries_needs_a_look_at_what_it_means() {
    let mut home = busy();
    home.summaries = Summaries::NotAsked;
    let mut part = opened(&home);
    let on = HomeRequest::Summaries { on: true };
    let offer = Tap("offer".into());
    let did = part.tap(&offer, &home, &cx(75));
    assert_ne!(asks(&did), Some(&on));
    let text = draw(&part, &home, 75);
    let words: Vec<_> = text.split_whitespace().collect();
    let means = "your Claude logins pay: at most 20 cents a day at API prices.";
    assert!(words.join(" ").contains(means), "{text}");
    let did = part.tap(&offer, &home, &cx(75));
    assert_eq!(asks(&did), Some(&on));
    for summaries in [Summaries::Off, Summaries::On] {
        home.summaries = summaries;
        assert!(!draw(&part, &home, 75).contains("Chapter summaries are off"));
    }
}

proptest! {
    /// Any keys, at any width, leave the highlight on something that is shown.
    #[test]
    fn the_highlight_is_always_on_a_row(
        keys in prop::collection::vec(0_usize..18, 0..40),
        width in 0_u16..120,
    ) {
        let home = busy();
        let mut part = Sessions::default();
        for key in keys {
            let code = [
                Code::Enter, Code::Tab, Code::Esc, Code::Up, Code::Down, Code::Left,
                Code::Right, Code::Home, Code::End, Code::PageUp, Code::PageDown,
                Code::Backspace, Code::Char('l'), Code::Char('o'), Code::Char('x'),
                Code::Char(' '), Code::Char('t'), Code::Delete,
            ][key];
            part.key(Key::plain(code), &home, &cx(width));
            let items = part.items(&home, &cx(width));
            prop_assert_eq!(items.get(part.index), Some(&part.at).filter(|_| !items.is_empty()));
            let marked = part.lines(&home, &cx(width)).into_iter().filter(|l| l.marked);
            // The search field marks its row too, because it has the text cursor.
            prop_assert!(marked.count() <= 2);
        }
    }
}

#[test]
fn what_the_person_folded_survives_a_restart() {
    let home = busy();
    let mut part = opened(&home);
    press(&mut part, &home, &[Code::Home, Code::Left]);
    part.key(
        Key {
            shift: true,
            ..Key::plain(Code::Tab)
        },
        &home,
        &cx(75),
    );
    let mut after = Sessions::default();
    after.restore(part.save());
    assert_eq!((after.by_time, &after.turned), (true, &part.turned));
    assert_eq!(after.turned.len(), 1);
    after.restore(Value::Null);
    assert!(!after.by_time);
}
