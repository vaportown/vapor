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
        room: None,
        tiles: false,
        beside: None,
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

/// Shift+Tab, which changes the order.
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

/// The question for the closed sessions that fit these words.
fn closed(words: &str) -> HomeRequest {
    HomeRequest::FindClosed {
        words: words.into(),
    }
}

#[test]
fn the_count_opens_the_list() {
    let mut home = busy();
    let mut part = Sessions::default();
    assert_eq!(draw(&part, &home, 75), ">9 working / 3 done");
    assert_eq!(part.wants(&home, &cx(75)), None);
    // The daemon looks for closed sessions while the open ones are on screen.
    press(&mut part, &home, &[Code::Enter]);
    assert_eq!(part.wants(&home, &cx(75)), Some(closed("")));
    assert_eq!(part.wants(&home, &cx(75)), None);
    assert!(part.open());

    home.sessions.retain(|s| s.place == Place::Elsewhere);
    let shut = Sessions::default();
    assert_eq!(draw(&shut, &home, 75), ">1 outside Rex");
    assert!(draw(&part, &home, 75).starts_with(" 1 outside Rex  Rex order"));
    home.sessions.clear();
    assert_eq!(shut.lines(&home, &cx(75)), []);
    // An open list stays open, so that the person can still look at the closed ones.
    assert!(draw(&part, &home, 75).starts_with(" No open sessions  Rex order"));
}

#[test]
fn the_list_follows_rex() {
    let home = busy();
    let part = opened(&home);
    assert_eq!(
        draw(&part, &home, 75),
        " 9 working / 3 done  Rex order
>Find in titles and chapters

 Vapor  5 working / 2 done
>● Fix the flaky upload test  Opus high         2m
   Found the race: the retry starts before the lock is released.
 ◆ Rotate the signing keys  Sol high          4m
   Run ./scripts/rotate-keys.sh --env staging --dry-run
 ◆ Add rate limits to the public API  Opus high         3m
   Which store should hold the counters?
 ◆ Name the new settings page  Sonnet high       2m
   What should the page be called?
 ◆ Compare the two map libraries  Neon high         1m
   Signed out. Sign in to continue.
 ○ Draft the 2.4 release notes  Sonnet high      14m
 ○ Trim the install script  Terra low         1h

 api  4 working
╭● Split billing into its own service  Fable max         1m
│  Moving the invoices table. Two of four steps are done.
╰● Write the billing migration  Opus xhigh        3m
   Checks the row counts before it drops the old columns.
 ● Port the search filters  Astra high        5m
   Filters pass. Sorting is next.
 ● Cut the cold start time  Sol xhigh         6m
   Measured 410 ms. Trying a smaller image.

 site  1 done
 ○ Fix the pricing table on phones  Sonnet high       2h

 Outside Rex  1
 Closed  2"
    );
    // A phone has no room for the models, and its headings are shorter.
    let phone = draw(&part, &home, 37);
    assert!(phone.contains("\n Vapor  5 / 2\n>● Fix the flaky upload test    2m\n"));
    // The count matters more than the words for the order.
    assert!(draw(&part, &home, 27).starts_with(" 9 working / 3 done  Rex\n"));
    assert!(draw(&part, &home, 20).starts_with(" 9 working / 3 done\n"));
}

#[test]
fn a_done_session_says_what_it_did_only_under_the_highlight() {
    let home = busy();
    let mut part = opened(&home);
    let words = "Lists the new upload lock and nine fixes.";
    assert!(!draw(&part, &home, 75).contains(words));
    press(&mut part, &home, &[Code::Down; 5]);
    assert_eq!(part.at, Item::Session("s5".into()));
    assert!(draw(&part, &home, 75).contains(words));
}

#[test]
fn a_session_without_usage_or_a_tab_says_so() {
    let mut home = busy();
    let group = "vapor".to_owned();
    home.sessions[0].place = Place::Detached { group };
    let mut part = opened(&home);
    let shows = |part: &Sessions, home: &Home, text: &str| {
        let list = draw(part, home, 75);
        assert!(list.contains(text), "{text} isn't in\n{list}");
    };
    // It stands at the end of its group.
    shows(
        &part,
        &home,
        "\n ○ Trim the install script  Terra low         1h
 ● Fix the flaky upload test  detached   Opus high         2m\n",
    );
    for (until, text) in [
        (Some(NOW + 1_800), "No usage left. It returns in 30m."),
        (Some(NOW - 1), "No usage left."),
        (None, "No usage left."),
    ] {
        home.sessions[0].state = SessionState::WaitingForUsage { until };
        part.changed(&home, &cx(75));
        shows(&part, &home, &format!("  2m\n   {text}\n"));
    }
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
fn the_last_update_puts_the_newest_first() {
    let home = busy();
    let mut part = opened(&home);
    part.key(SORT, &home, &cx(75));
    assert_eq!(
        titles(&part, &home)[..4],
        [
            "Compare the two map libraries",
            "Split billing into its own service",
            "Fix the flaky upload test",
            "Name the new settings page",
        ]
    );
    // The highlight stays on its session, and each row names its group.
    let list = draw(&part, &home, 75);
    assert!(list.starts_with(" 9 working / 3 done  Last updated\n"));
    for row in [
        "\n ● Split billing into its own service  api     Fable max         1m\n",
        "\n>● Fix the flaky upload test  Vapor   Opus high         2m\n",
        "\n\n Outside Rex  1\n Closed  2",
    ] {
        assert!(list.contains(row), "{row} isn't in\n{list}");
    }
}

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
    assert_eq!(
        draw(&part, &home, 75),
        " 2 of 12  Rex order
>lock

 Vapor
>● Fix the flaky upload test  Opus high         2m
   Chapter 4 of 4, Fix the race. The retry starts before the lock is released.
 ○ Draft the 2.4 release notes  Sonnet high      14m
   Chapter 2 of 2, Collect the fixes. Notes the new upload lock.

 Closed
   Make uploads resumable  closed 3 Dec
   Chapter 5 of 5, Locking. One writer for each file."
    );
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
    let list = draw(&part, &home, 75);
    let rows = "
>● Fix the flaky upload test  Opus high         2m
   4  Fix the race          The retry starts before the lock is released.
   3  Reproduce it          Fails 3 times in 50 with two uploads.
   2  Read the queue code   One worker owns the lock, two can retry.
   1  Set up the branch     Tests pass on a fresh checkout.
 ◆ Rotate the signing keys  Sol high          4m\n";
    assert!(list.contains(rows), "{list}");
    let phone = draw(&part, &home, 37);
    let rows = "
   3  Reproduce it
      Fails 3 times in 50 with two
      uploads.\n";
    assert!(phone.contains(rows), "{phone}");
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

#[test]
fn a_session_that_closes_is_looked_up_again() {
    let mut home = busy();
    let mut part = opened(&home);
    let gone = home.sessions.remove(1);
    part.changed(&home, &cx(75));
    // The next frame asks for the closed sessions, and the answer brings it back.
    let ask = part.wants(&home, &cx(75));
    assert_eq!(ask, Some(closed("")));
    let mut back = gone.clone();
    (back.state, back.place) = (SessionState::Closed, Place::Nowhere);
    let (sessions, chapters) = (vec![back], Vec::new());
    let reply = HomeReply::Found { sessions, chapters };
    part.reply_to(&ask.unwrap(), reply, &home, &cx(75));
    assert_eq!(part.closed.len(), 1);
    assert!(draw(&part, &home, 75).ends_with("\n Closed  3"));
    // Once it is open again, it isn't listed twice.
    home.sessions.push(gone);
    part.changed(&home, &cx(75));
    assert!(part.closed.is_empty());
}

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
            prop_assert_eq!(items.get(part.index), (!items.is_empty()).then_some(&part.at));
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
    part.key(SORT, &home, &cx(75));
    let mut after = Sessions::default();
    after.restore(part.save());
    assert_eq!((after.by_time, &after.turned), (true, &part.turned));
    assert_eq!(after.turned.len(), 1);
    after.restore(Value::Null);
    assert!(!after.by_time);
}
