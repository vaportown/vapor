// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting text to read on the whole screen, with real parts and made-up data.

use super::columns::tap;
use super::replies::{finished_screen, finished_with, pinned};
use super::selection::{Cell, NONE, copied, down, drag, key, up};
use super::*;
use crate::view::{CellWidth, letters};
use std::ops::Range;
use vapor_proto::home::MomentKind;

/// The end of a session's title, which a list also shows when it shortens the title.
const TITLE: &str = "upload test";

/// The message behind the first request.
fn message(cols: u16, rows: u16) -> Screen {
    let mut screen = opened(sample::busy(), true, cols, rows);
    let need = &screen.home.needs[0];
    let (session, version) = (need.session.clone(), queue::version(need));
    screen.read_from(session.unwrap(), Some(version));
    screen
}

/// Each kind of place where a person reads, and words that stand on one row there. A new one
/// belongs in this list.
fn places() -> Vec<(&'static str, Screen, Region, &'static str)> {
    let busy = |cols| opened(sample::busy(), true, cols, 48);
    let mission = |cols| {
        let mut screen = busy(cols);
        tap(&mut screen, "mission m1", 1_000);
        screen
    };
    let mut keys = opened(sample::quiet(), true, 80, 48);
    press(&mut keys, Code::Char('?'), 1_000);
    let mut updates = opened(updates::day(), true, 240, 43);
    updates::say(&mut updates, "s1", "First update", 1_000);
    let connect = opened(sample::first_run(), false, 80, 40);
    let mut found = busy(80);
    key(&mut found, Code::Char('f'), true, 1_000);
    let (page, side, tile) = (Region::Main, Region::Side, Region::Tiles);
    vec![
        ("a session", pinned(true, 80), page, "holds the lock"),
        ("one on a phone", pinned(true, 40), page, "holds the lock"),
        (
            "one beside others",
            pinned(true, 360),
            side,
            "holds the lock",
        ),
        ("an answer", finished_screen(80), page, "First sentence"),
        ("a message", message(80, 48), page, "staging --dry-run"),
        ("a mission", mission(80), side, "places read the"),
        ("one beside others", mission(164), side, "places read the"),
        ("a request", busy(80), page, "staging --dry-run"),
        ("a list", found, page, TITLE),
        ("a card", busy(80), tile, TITLE),
        ("a tile", busy(164), tile, "flaky upload"),
        ("the updates", updates, side, "First update"),
        ("the keys", keys, page, "go from row to row"),
        ("the setup", connect, page, "vapor connections add"),
        (
            "a view",
            super::super::panels::tests::notes(80),
            page,
            "Notes stay in the reader",
        ),
    ]
}

/// The first and the last cell of these words in this column.
fn cells(screen: &mut Screen, region: Region, words: &str) -> (Cell, Cell) {
    let find = |row: &Row| {
        let mut spots = row.spots.iter();
        spots.find_map(|spot| {
            let What::Words(text, _) = &spot.what else {
                return None;
            };
            let before = &text.as_str()[..text.as_str().find(words)?];
            let from = spot.x + before.width() as u16;
            Some(((from, row.y), (from + words.width() as u16 - 1, row.y)))
        })
    };
    let rows = screen.frame().rows.iter();
    let found = rows.filter(|row| row.region == region).find_map(find);
    found.unwrap_or_else(|| panic!("no {words:?} in {region:?} of\n{}", text(screen)))
}

/// The letters on the shade of a selection, with a bar between two rows.
fn lit(screen: &mut Screen) -> String {
    let shown = text(screen);
    let part = |line: &str, cells: Range<u16>| {
        let (mut at, mut part) = (0, String::new());
        for (letter, width) in letters(line) {
            part.push_str(if cells.contains(&at) { letter } else { "" });
            at += width as u16;
        }
        part
    };
    let rows = screen.frame().rows.iter().filter_map(|row| {
        let line = shown.lines().nth(row.y.into()).unwrap_or_default();
        Some(part(line, row.selected.clone()?))
    });
    rows.collect::<Vec<_>>().join("|")
}

/// From one cell to another one, as a hand does it.
fn select(screen: &mut Screen, (from, to): (Cell, Cell), ms: u64) {
    down(screen, from, ms);
    drag(screen, to, ms + 200);
    up(screen, to, ms + 250);
}

fn click(screen: &mut Screen, at: Cell, ms: u64) {
    down(screen, at, ms);
    up(screen, at, ms + 80);
}

/// What the screen asks for, and what it shows.
fn state(screen: &mut Screen) -> (Vec<String>, String) {
    let shown = text(screen);
    let asks = |effect: &Effect| format!("{effect:?}");
    let mut asked: Vec<_> = screen.effects().iter().map(asks).collect();
    // A frame that comes earlier asks earlier for the words that it shows.
    asked.sort();
    (asked, shown)
}

// [screen.select]
#[test]
fn every_text_to_read_selects_and_copies_in_the_same_way() {
    for (name, mut screen, region, words) in places() {
        let screen = &mut screen;
        let name = format!("{name} at {}", screen.cols);
        let (from, to) = cells(screen, region, words);
        let before = text(screen);
        screen.effects();

        // It is on the clipboard as soon as the button goes up, and the screen says so.
        down(screen, from, 20_000);
        assert_eq!(lit(screen), "", "{name}");
        drag(screen, to, 20_200);
        assert_eq!(lit(screen), words, "{name}");
        assert_eq!(copied(screen), NONE, "{name}");
        up(screen, to, 20_300);
        assert_eq!(copied(screen), [words], "{name}");
        assert_eq!(lit(screen), words, "{name}");
        let shown = text(screen);
        let says = format!("Copied {} letters", words.len());
        assert!(shown.contains(&says), "{name}\n{shown}");
        if screen.cols >= 80 && !screen.replies.open() && screen.panel.is_none() {
            assert!(shown.contains("Esc deselect"), "{name}\n{shown}");
        }

        // Esc drops only the highlight.
        key(screen, Code::Esc, false, 21_000);
        assert_eq!(lit(screen), "", "{name}");
        assert_eq!(text(screen), before, "{name}");

        // Ctrl+C copies the same once more, and then the highlight is gone, too.
        select(screen, (to, from), 22_000);
        assert_eq!(copied(screen), [words], "{name}");
        key(screen, Code::Char('c'), true, 23_000);
        assert_eq!(copied(screen), [words], "{name}");
        assert_eq!(lit(screen), "", "{name}");
        // Cmd+C leaves it there.
        select(screen, (from, to), 24_000);
        copied(screen);
        key(screen, Code::Copy, false, 25_000);
        assert_eq!(copied(screen), [words], "{name}");
        assert_eq!(lit(screen), words, "{name}");
        // Any other press lets go of it.
        down(screen, from, 26_000);
        assert_eq!(lit(screen), "", "{name}");
    }
}

/// Prose, a list, code, a long path, and writing without spaces.
const ANSWER: &str = "The retry starts before the lock is released, so two jobs write the same \
part. The second one wins, and nobody sees an error.

- Swap the two lines in the queue, so that the lock is released first.
- Add a test that holds the lock on purpose.

    cargo test upload::two_writers -- --nocapture --test-threads 1 --include-ignored

The log is in /var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/upload-two-writers/2026-12-29.log.

首頁與上傳頁面都會重試，直到鎖定被釋放為止，所以兩個工作會寫入同一個部分。 It ends here.";

// [screen.select] [screen.widths]
#[test]
fn wrapped_words_are_copied_as_the_lines_they_were() {
    for cols in [40, 60, 80, 120, 240, 360] {
        let mut screen = finished_with(cols, ANSWER);
        let screen = &mut screen;
        let region = Columns::of(cols)
            .side
            .map_or(Region::Main, |_| Region::Side);
        let (from, _) = cells(screen, region, "The retry");
        let (_, to) = cells(screen, region, "here.");
        select(screen, (from, to), 20_000);
        assert_eq!(copied(screen), [ANSWER], "{cols}");
        let lines = format!("Copied {} lines", ANSWER.lines().count());
        assert!(text(screen).contains(&lines), "{cols}\n{}", text(screen));
        let lit = lit(screen);
        assert!(lit.contains("||"), "an empty line shows, too: {lit}");

        // Three clicks take a line, however many rows it has. Two take a word or a path.
        let (at, _) = cells(screen, region, "lock");
        for ms in [21_000, 21_150, 21_300] {
            click(screen, at, ms);
        }
        let paragraph = ANSWER.lines().next().unwrap();
        assert_eq!(copied(screen), ["lock", paragraph], "{cols}");
        let (at, _) = cells(screen, region, "/var");
        for ms in [22_000, 22_150] {
            click(screen, at, ms);
        }
        let path = ANSWER
            .split_whitespace()
            .find(|word| word.starts_with("/var"));
        let path = path.unwrap().trim_end_matches('.');
        assert_eq!(copied(screen), [path], "{cols}");
    }
    // The same in a mission, whose rows are drawn elsewhere.
    for cols in [40, 60, 80, 164] {
        let mut screen = opened(sample::busy(), true, cols, 60);
        let screen = &mut screen;
        if cols == 40 {
            tap(screen, "missions", 500);
        }
        tap(screen, "mission m1", 1_000);
        let (from, _) = cells(screen, Region::Side, "Move billing to its own service.");
        let (_, to) = cells(screen, Region::Side, "see.");
        select(screen, (from, to), 20_000);
        let brief = &sample::busy().missions[1].brief;
        assert_eq!(copied(screen), [brief.as_str()], "{cols}\n{}", text(screen));
    }
}

// [screen.select] [screen.widths]
#[test]
fn an_error_that_needs_several_rows_is_copied_as_one_line() {
    let why = "Claude Code isn't signed in. Run vapor claude login --profile work in a terminal, \
               then press Enter here to start.";
    for cols in [40, 60, 80] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        let screen = &mut screen;
        screen.input(Input::Paste("Fix it".into()), 1_000);
        let effects = press(screen, Code::Enter, 2_000);
        let asked = |effect: &Effect| match effect {
            Effect::Ask(number, HomeRequest::Start { .. }) => Some(*number),
            _ => None,
        };
        let number = effects.iter().find_map(asked).unwrap();
        let refused = HomeReply::Refused {
            why: Refusal::Failed,
            say: why.into(),
        };
        screen.daemon(FromDaemon::Reply(number, refused), 3_000);
        let (from, _) = cells(screen, Region::Main, "Claude Code isn't");
        let (_, to) = cells(screen, Region::Main, "start.");
        assert!(from.1 < to.1, "{cols}");
        select(screen, (from, to), 20_000);
        assert_eq!(copied(screen), [why], "{cols}\n{}", text(screen));
    }
}

/// A cell of everything that a click can hit, once for each.
fn hits(screen: &mut Screen) -> Vec<Cell> {
    let mut seen = HashSet::new();
    let frame = screen.frame();
    let all = (0..screen_rows(frame)).flat_map(|y| (0..frame.cols).map(move |x| (x, y)));
    let new = |(x, y): &Cell| {
        targets::hit(frame, *x, *y).is_some_and(|hit| seen.insert((hit.which as usize, hit.tap.0)))
    };
    all.filter(new).collect()
}

fn screen_rows(frame: &Frame) -> u16 {
    frame.rows.iter().map(|row| row.y + 1).max().unwrap_or(0)
}

// [screen.tap] [screen.select]
#[test]
fn a_click_on_a_row_does_the_same_once_the_button_goes_up() {
    let mut rows = 0;
    for (cols, high) in [(40, 24), (80, 48), (164, 48)] {
        let made = || opened(sample::busy(), true, cols, high);
        for at in hits(&mut made()) {
            let (col, row) = at;
            let (mut tapped, mut clicked) = (made(), made());
            tapped.input(Input::Tap { col, row }, 2_000);
            down(&mut clicked, at, 2_000);
            // A redraw comes in between, and the hand isn't still.
            let waits = clicked.selection.waits();
            rows += usize::from(waits);
            clicked.frame();
            clicked.settle(2_020);
            drag(&mut clicked, (col + 1, row), 2_040);
            up(&mut clicked, (col + 1, row), 2_080);
            tapped.settle(2_080);
            let name = format!("{cols}x{high} at {at:?}, waits: {waits}");
            assert_eq!(state(&mut clicked), state(&mut tapped), "{name}");
        }
    }
    assert!(rows > 20, "only {rows} rows waited for the button");
}

// [screen.tap] [screen.guard] [screen.select]
#[test]
fn no_row_moves_under_a_button_that_is_down() {
    let opens = |screen: &mut Screen| screen.reading_session().map(str::to_owned);
    let mut fewer = sample::busy();
    fewer.version += 1;
    fewer.needs.clear();
    let made = || {
        let mut screen = opened(sample::busy(), true, 80, 48);
        let (at, _) = cells(&mut screen, Region::Tiles, TITLE);
        (screen, at)
    };
    // The news waits until the button is up, and the click opens what the person aimed at.
    let (mut screen, at) = made();
    down(&mut screen, at, 2_000);
    screen.daemon(all(fewer.clone()), 2_100);
    screen.settle(2_600);
    assert_eq!(cells(&mut screen, Region::Tiles, TITLE).0, at);
    up(&mut screen, at, 2_700);
    assert_eq!(opens(&mut screen).as_deref(), Some("s0"));

    // Nobody holds it down for that long. The rows moved, so this opens nothing.
    let (mut screen, at) = made();
    down(&mut screen, at, 2_000);
    screen.daemon(all(fewer.clone()), 2_100);
    screen.settle(7_100);
    assert_ne!(cells(&mut screen, Region::Tiles, TITLE).0, at);
    screen.effects();
    up(&mut screen, at, 7_500);
    assert_eq!(opens(&mut screen), None);
    assert_eq!(state(&mut screen).0, Vec::<String>::new());

    // Those rows were on their way when the person clicked, so it still opens the same session.
    for (released, opens_then) in [(2_100, Some("s0")), (2_500, None)] {
        let (mut screen, (col, row)) = made();
        screen.daemon(all(fewer.clone()), 2_000);
        screen.prepare();
        screen.input_at(Input::Press { col, row }, 2_020, 2_010);
        screen.shown(2_030);
        screen.input_at(Input::Release { col, row }, released, released);
        assert_eq!(opens(&mut screen).as_deref(), opens_then, "{released}");
    }

    // Holding it on a row that has just come gives nobody the time to read it.
    for (pressed, opens_then) in [(3_100, None), (3_500, Some("s0"))] {
        let (mut screen, _) = made();
        screen.daemon(all(fewer.clone()), 3_000);
        let (at, _) = cells(&mut screen, Region::Tiles, TITLE);
        down(&mut screen, at, pressed);
        up(&mut screen, at, 4_500);
        assert_eq!(opens(&mut screen).as_deref(), opens_then, "{pressed}");
    }
}

// [screen.select] [screen.tap]
#[test]
fn a_button_that_nobody_saw_go_up_copies_nothing() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let (from, to) = cells(screen, Region::Main, "holds the lock");
    down(screen, from, 10_000);
    drag(screen, to, 10_200);
    let (col, row) = to;
    screen.input(Input::Point { col, row }, 10_300);
    assert_eq!(copied(screen), NONE);
    assert_eq!(lit(screen), "holds the lock");
    assert!(
        text(screen).contains("14 letters selected"),
        "{}",
        text(screen)
    );
    // The pointer only looks around now.
    screen.input(Input::Drag { col: 2, row }, 10_400);
    assert_eq!(lit(screen), "holds the lock");
    key(screen, Code::Char('c'), true, 11_000);
    assert_eq!(copied(screen), ["holds the lock"]);

    // Behind the last word there is nothing to select, so Esc does at once what it always does.
    let ((_, row), _) = cells(screen, Region::Main, "lines again.");
    down(screen, (40, row), 12_000);
    drag(screen, (50, row), 12_200);
    screen.input(Input::Point { col: 50, row }, 12_300);
    assert_eq!(lit(screen), "");
    key(screen, Code::Esc, false, 13_000);
    assert_eq!(screen.reading_session(), None);

    // A click whose end comes as a move still counts. One that nobody ended does not.
    for (moved, opens) in [(20_200, Some("s0")), (21_000, None)] {
        let mut screen = opened(sample::busy(), true, 80, 48);
        let (at, _) = cells(&mut screen, Region::Tiles, TITLE);
        down(&mut screen, at, 20_000);
        let (col, row) = at;
        screen.input(Input::Point { col, row }, moved);
        up(&mut screen, at, moved + 100);
        assert_eq!(screen.reading_session(), opens, "{moved}");
    }
}

// [screen.select]
#[test]
fn ctrl_c_copies_what_is_selected_and_leaves_the_draft() {
    let mut screen = opened(sample::busy(), true, 164, 48);
    let screen = &mut screen;
    screen.input(Input::Paste("Draft".into()), 1_000);
    let words = cells(screen, Region::Tiles, "flaky upload");
    select(screen, words, 10_000);
    copied(screen);
    key(screen, Code::Char('c'), true, 11_000);
    assert_eq!(copied(screen), ["flaky upload"]);
    assert_eq!(draft(screen), "Draft");
    // Ctrl+Y puts it where the cursor is, like what a field copied or cut.
    key(screen, Code::Char('y'), true, 12_000);
    assert_eq!(draft(screen), "Draftflaky upload");
    // The next one clears the prompt, as it always does.
    key(screen, Code::Char('c'), true, 13_000);
    assert_eq!(copied(screen), NONE);
    assert_eq!(draft(screen), "");

    // While a click waits, the marks of a field stay.
    screen.input(Input::Paste("Draft".into()), 20_000);
    key(screen, Code::All, false, 21_000);
    assert_eq!(lit(screen), "Draft");
    down(screen, words.0, 22_000);
    assert_eq!(lit(screen), "Draft");
    // Only one text has a highlight at a time.
    drag(screen, words.1, 22_300);
    assert_eq!(lit(screen), "flaky upload");
    up(screen, words.1, 22_400);
    assert_eq!(copied(screen), ["flaky upload"]);
}

// [screen.select] [screen.widths]
#[test]
fn a_selection_stays_in_its_column() {
    for (region, words) in [
        (Region::Side, "places read the"),
        (Region::Main, "--env staging"),
    ] {
        let mut screen = opened(sample::busy(), true, 164, 48);
        let screen = &mut screen;
        tap(screen, "mission m1", 1_000);
        let (from, _) = cells(screen, region, words);
        for to in [(0, 0), (163, 0), (0, 47), (163, 47)] {
            down(screen, from, 10_000);
            drag(screen, to, 10_300);
            let frame = screen.frame();
            let lit = frame.rows.iter().filter(|row| row.selected.is_some());
            let regions: Vec<_> = lit.map(|row| row.region).collect();
            assert!(!regions.is_empty(), "{region:?} to {to:?}");
            assert!(regions.iter().all(|r| *r == region), "{region:?} to {to:?}");
            up(screen, to, 10_400);
        }
    }
}

// [screen.tap] [screen.select]
#[test]
fn a_click_that_slips_still_opens_the_row() {
    // How many cells it slips, after how long, and whether that is still a click.
    for (across, after, click) in [
        (3, 80, true),
        (4, 80, false),
        (1, 300, true),
        (2, 300, false),
    ] {
        let mut screen = opened(sample::busy(), true, 80, 48);
        let screen = &mut screen;
        let (at, _) = cells(screen, Region::Tiles, TITLE);
        let to = (at.0 + across, at.1);
        down(screen, at, 20_000);
        drag(screen, to, 20_000 + after);
        up(screen, to, 20_020 + after);
        let name = format!("{across} cells after {after} ms");
        assert_eq!(screen.reading_session().is_some(), click, "{name}");
        let part = (!click).then(|| TITLE[..=usize::from(across)].to_owned());
        assert_eq!(copied(screen), Vec::from_iter(part), "{name}");
    }

    // Over a slow connection, both ends of a click come at once. It drops the highlight and
    // opens the row.
    let mut screen = opened(sample::busy(), true, 80, 48);
    let screen = &mut screen;
    let words = cells(screen, Region::Tiles, TITLE);
    select(screen, words, 10_000);
    let (col, row) = words.0;
    screen.input_at(Input::Press { col, row }, 12_000, 12_000);
    screen.input_at(Input::Release { col, row }, 12_000, 12_000);
    assert_eq!(screen.reading_session(), Some("s0"));
    assert_eq!(lit(screen), "");
}

// [screen.select] [screen.widths]
#[test]
fn no_text_moves_when_the_words_about_a_copy_come_or_go() {
    let lines: Vec<_> = (0..200).map(|n| format!("line {n:03}")).collect();
    for cols in [40, 44, 46, 56, 58, 60, 80, 240] {
        let region = Columns::of(cols)
            .side
            .map_or(Region::Main, |_| Region::Side);
        // This status stands where the words about a copy come.
        let mut sent = pinned(true, cols);
        sent.input(Input::Paste("Reply".into()), 1_000);
        press(&mut sent, Code::Enter, 2_000);
        for (name, mut screen) in [
            ("idle", pinned(true, cols)),
            ("at work", pinned(false, cols)),
            ("a request", message(cols, 23)),
            ("a reply on its way", sent),
        ] {
            let screen = &mut screen;
            let id = screen.reading_session().unwrap().to_owned();
            updates::say(screen, &id, &lines.join("\n"), 5_000);
            let (at, _) = cells(screen, region, "line 000");
            let (by, col, row) = (500, at.0, at.1);
            screen.input(Input::Wheel { by, col, row }, 9_000);
            let name = format!("{name} at {cols}");
            let (from, to) = cells(screen, region, "line 195");
            for ms in [10_000, 12_000, 14_000] {
                select(screen, (from, to), ms);
                assert_eq!(copied(screen), ["line 195"], "{name}");
                assert!(text(screen).contains("Copied"), "{name}\n{}", text(screen));
            }
            for ms in [16_000, 16_150] {
                click(screen, to, ms);
            }
            assert_eq!(copied(screen), ["195"], "{name}");
            if screen.replies.field().is_none() {
                continue;
            }
            // The words about a reply that is selected move nothing, either.
            screen.input(Input::Paste("Fix it".into()), 17_000);
            for (code, ctrl, ms) in [
                (Code::All, false, 18_000),
                (Code::Char('c'), true, 19_000),
                (Code::Char('u'), true, 20_000),
            ] {
                key(screen, code, ctrl, ms);
                assert_eq!(
                    cells(screen, region, "line 195").0,
                    from,
                    "{name}: {code:?}"
                );
            }
            assert_eq!(copied(screen), ["Fix it"], "{name}");
        }
    }
}

// [screen.select] [screen.widths]
#[test]
fn a_drag_across_a_field_copies_its_lines() {
    let request = "Fix the upload test, which fails about once a day.\n\nKeep the old names, so \
                   that nothing else has to change for it.";
    for cols in [40, 80, 164] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        let screen = &mut screen;
        screen.input(Input::Paste(request.into()), 1_000);
        let (_, from) = cells(screen, Region::Main, "Needs you");
        let (to, _) = cells(screen, Region::Main, "Fix the");
        assert!(from.1 >= to.1 + 3, "{cols}");
        select(screen, (from, to), 20_000);
        let copied = copied(screen);
        let lines = format!("{request}\n");
        assert!(copied[0].starts_with(&lines), "{cols}: {copied:?}");
    }
}

/// The number of the first line in view, and its row.
fn top(screen: &mut Screen) -> (u16, u32) {
    let shown = text(screen);
    let line = |(y, line): (usize, &str)| {
        let number = line.trim().strip_prefix("line ")?;
        Some((y as u16, number.get(..3)?.parse().ok()?))
    };
    let found = shown.lines().enumerate().find_map(line);
    found.unwrap_or_else(|| panic!("{shown}"))
}

// [screen.select]
#[test]
fn a_drag_beyond_the_page_brings_the_next_rows_and_scrolling_keeps_it() {
    let lines: Vec<_> = (0..200).map(|n| format!("line {n:03}")).collect();
    let mut screen = finished_with(80, &lines.join("\n"));
    let screen = &mut screen;
    assert_eq!(top(screen).1, 0);
    let (from, _) = cells(screen, Region::Main, "line 003");
    down(screen, from, 10_000);
    // The last row of the screen is below the text, so the next ones come at their own pace.
    drag(screen, (from.0, 38), 10_300);
    let first = top(screen).1;
    assert!((1..=5).contains(&first), "{first}");
    drag(screen, (from.0 + 1, 38), 10_310);
    assert_eq!(top(screen).1, first);
    assert_eq!(screen.selection.wake_at(), Some(10_360));
    let mut times = 0;
    while let Some(due) = screen.selection.wake_at() {
        screen.settle(due);
        screen.frame();
        times += 1;
        assert!(times < 250);
    }
    up(screen, (from.0, 38), 60_000);
    assert_eq!(copied(screen), [lines[3..].join("\n")]);

    // It stays on its words while they scroll, also out of view.
    let (from, to) = cells(screen, Region::Main, "line 190");
    select(screen, (from, to), 61_000);
    copied(screen);
    let (col, row) = from;
    for (by, words) in [(-3, "line 190"), (-90, ""), (93, "line 190")] {
        screen.input(Input::Wheel { by, col, row }, 62_000);
        assert_eq!(lit(screen), words, "{by}");
    }
    screen.input(Input::Wheel { by: -90, col, row }, 63_000);
    key(screen, Code::Char('c'), true, 64_000);
    assert_eq!(copied(screen), ["line 190"]);

    // The wheel brings more while the button is down.
    let number = top(screen).1;
    let (from, _) = cells(screen, Region::Main, &lines[number as usize]);
    down(screen, from, 70_000);
    drag(screen, (from.0 + 7, from.1 + 1), 70_200);
    screen.input(
        Input::Wheel {
            by: 10,
            col: from.0 + 7,
            row: from.1 + 1,
        },
        70_300,
    );
    up(screen, (from.0 + 7, from.1 + 1), 70_400);
    let (first, last) = (number as usize, number as usize + 11);
    assert_eq!(copied(screen), [lines[first..=last].join("\n")]);
}

// [screen.select] [screen.tap]
#[test]
fn a_blank_line_of_an_answer_selects_and_a_click_below_it_still_goes_to_the_reply() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let mut answer = sample::busy().recent.remove(0);
    answer.seq += 1;
    let mut moment = answer.moments.remove(0);
    (moment.kind, moment.text) = (MomentKind::Said, "First part.\n\nSecond part.".into());
    answer.moments = vec![moment];
    let change = HomeChange {
        version: screen.home.version + 1,
        recent: vec![answer],
        ..HomeChange::default()
    };
    let change = FromDaemon::Event(HomeEvent::Change(Box::new(change)));
    screen.daemon(change, 5_000);
    screen.input(Input::Paste("Reply".into()), 9_000);
    key(screen, Code::Char('a'), true, 9_100);
    let place = |screen: &mut Screen| {
        let rows = &screen.frame().rows;
        let typed = rows.iter().find(|row| row.cursor.is_some());
        typed.map(|row| (row.y, row.cursor))
    };
    let first = place(screen);
    let (from, _) = cells(screen, Region::Main, "First part.");
    let (_, to) = cells(screen, Region::Main, "Second part.");
    let blank = (from.0, from.1 + 1);
    // Words take no click, and no line between them does. The cursor stays in the reply.
    for (at, ms) in [(from, 9_500), (blank, 10_000)] {
        click(screen, at, ms);
        assert_eq!(place(screen), first, "{at:?}");
    }
    select(screen, (blank, to), 11_000);
    assert_eq!(copied(screen), ["Second part."]);
    assert_eq!(place(screen), first);
    select(screen, (from, to), 12_000);
    assert_eq!(copied(screen), ["First part.\n\nSecond part."]);
    click(screen, (to.0, to.1 + 4), 13_000);
    assert_ne!(place(screen), first, "{}", text(screen));
    assert_eq!(copied(screen), NONE);
}
