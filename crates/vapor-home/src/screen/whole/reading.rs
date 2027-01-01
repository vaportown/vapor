// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting text to read on the whole screen, with real parts and made-up data.

use super::columns::tap;
use super::replies::{finished_screen, finished_with, pinned};
use super::selection::{Cell, NONE, copied, down, drag, key, up};
use super::*;
use crate::cursor::Field;
use crate::first_run::{Computer, LocalModelInfo, LocalState, OllamaStatus, Program};
use crate::screen::selection::On;
use crate::view::{CellWidth, letters};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vapor_proto::home::MomentKind;

mod changes;
mod random;

/// Where an open session stands in a window with this many columns.
fn conversation(cols: u16) -> Region {
    let side = Columns::of(cols).side;
    side.map_or(Region::Main, |_| Region::Side)
}

/// Time passes, a frame is laid out, and the terminal takes it.
fn pass(screen: &mut Screen, ms: u64) {
    screen.settle(ms);
    screen.prepare();
    screen.shown(ms + 2);
}

/// A working session that fits above the fold even when titles wrap.
const TITLE: &str = "Cut the cold";
const SESSION: &str = "s10";

/// The message behind the first request.
fn message(cols: u16, rows: u16) -> Screen {
    let mut screen = opened(sample::busy(), true, cols, rows);
    let need = &screen.home.needs[0];
    let (session, version) = (need.session.clone(), queue::version(need));
    screen.read_from(session.unwrap(), Some(version));
    screen
}

fn address(url: &str) -> Screen {
    let mut screen = finished_with(80, &format!("[Report]({url})"));
    let tap = tap_words(screen.frame(), "Report").unwrap();
    screen.input(tap, screen.ms + HOLD + 2);
    assert!(screen.links.is_some());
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
        ("a list", found, page, "upload test"),
        ("a card", busy(80), tile, TITLE),
        ("a tile", busy(164), tile, "flaky upload"),
        ("the updates", updates, side, "First update"),
        ("the keys", keys, page, "go from row to row"),
        ("the setup", connect, page, "vapor connections add"),
        (
            "a web link",
            address("https://example.org/info"),
            page,
            "example.org/info",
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
    letters_in(screen, |row| row.selected.clone()).join("|")
}

/// The letters in these cells of each row.
fn letters_in(screen: &mut Screen, cells: impl Fn(&Row) -> Option<Range<u16>>) -> Vec<String> {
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
        Some(part(line, cells(row)?))
    });
    rows.collect()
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
    let mut asks = |mut effect: Effect| {
        // Every request has a key of its own.
        if let Effect::Ask(_, HomeRequest::Start { key, .. }) = &mut effect {
            key.clear();
        }
        format!("{effect:?}")
    };
    let mut asked: Vec<_> = screen.effects().into_iter().map(&mut asks).collect();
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
        if screen.cols >= 80 && !screen.replies.open() && screen.links.is_none() {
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
        // Another press leaves it, too, and a click ends it.
        down(screen, from, 26_000);
        assert_eq!(lit(screen), words, "{name}");
        up(screen, from, 26_100);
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
fn a_path_in_a_narrow_table_copies_as_one_word() {
    let path = "/project/notes/2026/components/a-long-name-for-the-last-directory/file.rs";
    for answer in [
        format!("| Path |\n| --- |\n| {path} |"),
        format!("| Path | Result |\n| --- | --- |\n| {path} | **OK** |"),
    ] {
        let mut screen = finished_with(40, &answer);
        let (at, _) = cells(&mut screen, Region::Main, "/project");
        for ms in [21_000, 21_150] {
            click(&mut screen, at, ms);
        }
        assert_eq!(copied(&mut screen), [path], "{}", text(&mut screen));
    }
}

// [screen.select]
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
        // Copy the visible bullets, keeping the original line breaks and command indent.
        assert_eq!(copied(screen), [ANSWER.replace("\n- ", "\n• ")], "{cols}");
        let lines = format!("Copied {} lines", ANSWER.lines().count());
        assert!(text(screen).contains(&lines), "{cols}\n{}", text(screen));
        let lit = lit(screen);
        // A column to the right can leave a space on the empty line.
        assert!(
            lit.split('|').any(|row| row.trim().is_empty()),
            "an empty line shows, too: {lit}"
        );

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

/// A wide window whose preview says this about one of the rows that the arrows go through.
fn preview(words: &str) -> Screen {
    let mut screen = opened(sample::busy(), true, 240, 48);
    let says = |row: &Row| {
        let text = row.spots.iter().map(|spot| match &spot.what {
            What::Words(text, _) => text.as_str(),
            _ => "",
        });
        row.region == Region::Side && text.collect::<String>().contains(words)
    };
    for n in 1..20 {
        if screen.frame().rows.iter().any(says) {
            return screen;
        }
        press(&mut screen, Code::Down, 500 * n);
    }
    panic!("no preview says {words:?}");
}

// [screen.select]
#[test]
fn a_label_is_no_part_of_the_line_beside_it() {
    let reset = "1 until 3 Jan. Vapor claims it when this login is empty.";
    let asks = "Add rate limits to the public API, 600 calls a minute for each key.";
    let previews = [
        ("Vapor claims it", "claims", reset),
        ("each key.", "each key", asks),
        (
            "bench/markers.ts",
            "bench/markers",
            "bun run bench/markers.ts",
        ),
        (
            "src/settings/page.tsx",
            "settings/page",
            "src/settings/page.tsx",
        ),
    ];
    let previews = previews.map(|(words, word, line)| (preview(words), Region::Side, word, line));
    let mut found = opened(sample::busy(), true, 240, 48);
    key(&mut found, Code::Char('f'), true, 1_000);
    for letter in "upload".chars() {
        press(&mut found, Code::Char(letter), 2_000);
    }
    let setup = opened(sample::defaults(), true, 100, 40);
    let best = "Best uses up your limits sooner.";
    let mut mission = opened(sample::busy(), true, 240, 87);
    tap(&mut mission, "mission m1", 1_000);
    let entry = "Started a worker for the reads. The writes wait until every read is moved.";
    let all = previews.into_iter().chain([
        (mission, Region::Side, "worker for", entry),
        (found, Region::Side, "the race", "Fix the race"),
        (setup, Region::Main, "limits", best),
    ]);
    for (mut screen, region, word, line) in all {
        let screen = &mut screen;
        let (at, _) = cells(screen, region, word);
        for ms in [20_000, 20_180, 20_360] {
            click(screen, at, ms);
        }
        assert_eq!(copied(screen).last().map(String::as_str), Some(line));
    }
    // Two clicks on the label itself take its word.
    let screen = &mut preview("Vapor claims it");
    let (at, _) = cells(screen, Region::Side, "Free reset");
    for ms in [20_000, 20_180] {
        click(screen, at, ms);
    }
    assert_eq!(copied(screen), ["Free"]);
}

// [screen.select]
#[test]
fn a_drag_takes_the_labels_on_its_way_and_no_blank_one() {
    let reset = "empty, resets Mon 2pm\nFree reset  1 until";
    let ran = "bun run bench/markers.ts\nfirst     148 KB";
    for (from, to, copy) in [
        ("empty, resets Mon 2pm", "1 until", reset),
        ("bun run bench/markers.ts", "first     148 KB", ran),
        ("minute for", "each key.", "minute for each key."),
    ] {
        let screen = &mut preview(to);
        let (first, _) = cells(screen, Region::Side, from);
        let (_, last) = cells(screen, Region::Side, to);
        select(screen, (first, last), 20_000);
        assert_eq!(copied(screen), [copy]);
    }
}

// [screen.select] [screen.foot]
#[test]
fn the_words_of_the_last_row_are_text_too() {
    for (cols, rows) in [(80, 48), (164, 48), (240, 43)] {
        let screen = &mut opened(sample::busy(), true, cols, rows);
        // The model picker puts the full release in the last row.
        press(screen, Code::Tab, 1_000);
        let frame = screen.frame();
        let last = frame.rows.iter().max_by_key(|row| row.y).unwrap();
        let words = last.spots.iter().find_map(|spot| match &spot.what {
            What::Words(text, _) if spot.tap.is_none() && text.as_str().trim().len() > 3 => {
                Some((text.as_str().trim_end().to_owned(), (spot.x, last.y)))
            }
            _ => None,
        });
        let (words, (col, row)) = words.unwrap_or_else(|| panic!("{}", text(screen)));
        let end = (col + words.width() as u16 - 1, row);
        down(screen, (col, row), 10_000);
        drag(screen, end, 10_200);
        // How much is selected isn't said here as long as the pointer is on these words.
        assert_eq!(lit(screen).trim(), words.trim(), "{cols}x{rows}");
        up(screen, end, 10_250);
        assert_eq!(copied(screen), [words.trim()], "{cols}x{rows}");
    }
}

/// The rows of each text in this frame, by their numbers. A tile is a text of its own.
fn numbered(frame: &Frame) -> HashMap<(Region, String, u16), BTreeMap<usize, &Row>> {
    let mut all = HashMap::<_, BTreeMap<_, _>>::new();
    for row in &frame.rows {
        let text = match row.region {
            Region::Tiles => (row.region, row.key.clone(), 0),
            _ => (row.region, String::new(), row.margins.from),
        };
        if let Some(nth) = row.nth {
            all.entry(text).or_default().insert(nth, row);
        }
    }
    all
}

/// Longer than what a few rows have room for.
const LONG: &str = "The worker that holds the lock writes its number first, and each of the others \
    reads it before it tries again, so that no upload starts twice while a slow one still runs on \
    another machine";

// [screen.select]
#[test]
fn a_line_that_is_cut_at_an_edge_goes_on_out_of_view() {
    // Exercise both edges even when the status comes first in the column.
    let mut home = sample::busy();
    home.missions
        .iter_mut()
        .find(|m| m.id == "m1")
        .unwrap()
        .status = [LONG; 18].join(" ");
    let mut mission = opened(home, true, 80, 48);
    tap(&mut mission, "mission m1", 1_000);
    let mut found = opened(sample::busy(), true, 80, 48);
    key(&mut found, Code::Char('f'), true, 1_000);
    let answer = finished_with(80, &[LONG; 3].join(" "));
    let link = address(&format!("https://example.org/{}", "abcdef".repeat(80)));
    let (page, side) = (Region::Main, Region::Side);
    // Each of these puts its rows on the screen in its own way.
    for (name, mut screen, region, cols, rows) in [
        ("a column", mission, side, 80, 30),
        ("a list", found, page, 44, 30),
        ("an answer", answer, page, 44, 12),
        ("a web link", link, page, 30, 8),
    ] {
        screen.resize(cols, rows);
        let mut frames = Vec::new();
        for step in 0..80 {
            let frame = screen.frame().clone();
            let mut rows = frame.rows.iter();
            let Some(row) = rows.find(|row| row.region == region && row.nth.is_some()) else {
                panic!("{name} at {step}\n{}", text(&mut screen));
            };
            let (col, row) = (row.start, row.y);
            frames.push(frame);
            screen.input(Input::Wheel { by: 1, col, row }, 60_000 + step * 500);
        }
        let mut joins = HashMap::<_, HashMap<_, _>>::new();
        for (text, rows) in frames.iter().flat_map(numbered) {
            let rows = rows.into_iter().map(|(nth, row)| (nth, row.join));
            joins.entry(text).or_default().extend(rows);
        }
        let mut cut = [0, 0];
        for frame in &frames {
            for (text, rows) in numbered(frame).into_iter().filter(|(of, _)| of.0 == region) {
                let goes_on = |nth: &usize| joins[&text].get(nth).is_some_and(|j| *j != Join::Line);
                let (first, last) = (*rows.keys().min().unwrap(), *rows.keys().max().unwrap());
                let above = (0..=first).rev().take_while(goes_on).last();
                let below = (last + 1..).take_while(goes_on).last();
                let above = above.map_or(first, |nth| nth - 1)..first;
                let below = last + 1..below.unwrap_or(last) + 1;
                cut[0] += above.len();
                cut[1] += below.len();
                let beyond = rows.values().flat_map(|row| &row.beyond);
                let beyond: Vec<_> = beyond.filter_map(|row| row.nth).collect();
                assert_eq!(beyond, Vec::from_iter(above.chain(below)), "{name}");
            }
        }
        assert!(cut[0] > 0 && cut[1] > 0, "{name}: {cut:?}");
    }
}

// [sessions.options] [screen.select]
#[test]
fn words_copied_from_the_screen_replace_a_closed_request_on_the_clipboard() {
    const REQUEST: &str = "Fix the upload";
    const WORDS: &str = "staging --dry-run";
    let marks = |screen: &Screen| screen.saved_parts()["prompt"]["field"]["of"].to_string();
    for copies in [false, true] {
        let mut screen = opened(sample::busy(), true, 80, 48);
        let screen = &mut screen;
        let field = serde_json::json!({ "text": REQUEST, "at": REQUEST.len() });
        let saved = serde_json::json!({ "field": field, "from": "old" });
        screen.parts[Which::Prompt as usize].restore(saved);
        key(screen, Code::All, false, 1_000);
        key(screen, Code::Cut, false, 2_000);
        assert_eq!(copied(screen), [REQUEST]);
        if copies {
            let (from, to) = cells(screen, Region::Main, WORDS);
            select(screen, (from, to), 10_000);
            assert_eq!(copied(screen), [WORDS]);
        }
        // The same words then come from somewhere else, and they are a new request.
        screen.input(Input::Paste(REQUEST.into()), 20_000);
        assert_eq!(draft(screen), REQUEST);
        assert_eq!(marks(screen).contains("old"), !copies, "{}", marks(screen));
    }
}

// [screen.select]
#[test]
fn the_number_in_a_chart_is_text_too() {
    let screen = &mut opened(sample::busy(), true, 164, 48);
    let label = |row: &Row| {
        row.spots.iter().find_map(|spot| match &spot.what {
            What::Curve(slice) => {
                let (at, says) = slice.label()?;
                Some((says, spot.x + at, row.y))
            }
            _ => None,
        })
    };
    let found = screen.frame().rows.iter().find_map(label);
    let (says, col, row) = found.unwrap_or_else(|| panic!("{}", text(screen)));
    let end = (col + says.len() as u16 - 1, row);
    select(screen, ((col, row), end), 10_000);
    assert_eq!(copied(screen), [says.as_str()]);
    // What stands beside the chart keeps its place.
    select(screen, ((0, row), (163, row)), 20_000);
    let all = copied(screen).pop().unwrap_or_default();
    let shown = text(screen);
    let shown = shown.lines().nth(row.into()).unwrap_or_default();
    let words = |line: &str| {
        line.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let shown = words(shown);
    assert!(
        words(&all).iter().all(|word| shown.contains(word)),
        "{all:?} in {shown:?}"
    );
}

/// A cell for each thing that a click can hit, and at most three for each kind of thing.
fn hits(screen: &mut Screen) -> Vec<Cell> {
    let (mut seen, mut alike) = (HashSet::new(), HashMap::new());
    let frame = screen.frame();
    let all = (0..screen_rows(frame)).flat_map(|y| (0..frame.cols).map(move |x| (x, y)));
    let new = |(x, y): &Cell| {
        targets::hit(frame, *x, *y).is_some_and(|hit| {
            let does = hit.tap.0.split(' ').next().map(str::to_owned);
            let (which, button) = (hit.which as usize, hit.button);
            if !seen.insert((which, hit.tap.0, button)) {
                return false;
            }
            let alike = alike.entry((which, does, button)).or_insert(0);
            *alike += 1;
            *alike <= 3
        })
    };
    all.filter(new).collect()
}

/// The first and the last cell of a word that does the same as the rest of its row.
fn button(screen: &mut Screen, word: &str) -> (Cell, Cell) {
    let rows = screen.frame().rows.iter().filter(|row| row.tap.is_some());
    let mut spots = rows.flat_map(|row| row.spots.iter().map(move |spot| (row, spot)));
    let found = spots.find_map(|(row, spot)| {
        let is = matches!(&spot.what, What::Words(text, _) if text.as_str() == word);
        let cells = ((spot.x, row.y), (spot.x + spot.width - 1, row.y));
        (is && spot.tap == row.tap).then_some(cells)
    });
    found.unwrap_or_else(|| panic!("no {word:?} at the end of a row of\n{}", text(screen)))
}

fn screen_rows(frame: &Frame) -> u16 {
    frame.rows.iter().map(|row| row.y + 1).max().unwrap_or(0)
}

/// A cell where a click hits nothing.
fn nowhere(screen: &mut Screen) -> Cell {
    let frame = screen.frame();
    let mut all = (0..screen_rows(frame)).flat_map(|y| (0..frame.cols).map(move |x| (x, y)));
    all.find(|(x, y)| targets::hit(frame, *x, *y).is_none())
        .unwrap()
}

// [screen.tap] [screen.select]
#[test]
fn a_click_does_the_same_once_the_button_goes_up() {
    let (mut rows, mut buttons) = (0, 0);
    let days: [fn(u16, u16) -> Screen; 3] = [
        |cols, rows| opened(sample::busy(), true, cols, rows),
        |cols, rows| opened(sample::first_run(), false, cols, rows),
        // A paste took too long, and the words about it are still there.
        |cols, rows| {
            let mut screen = opened(sample::busy(), true, cols, rows);
            screen.input(Input::PasteStopped("A slow draft".into()), 500);
            screen.input(Input::PasteEnd, 600);
            screen
        },
    ];
    for (cols, high, day) in [(40, 24, 0), (164, 48, 0), (80, 48, 1), (80, 48, 2)] {
        let made = || days[day](cols, high);
        for at in hits(&mut made()) {
            let (col, row) = at;
            let (mut tapped, mut clicked) = (made(), made());
            let nowhere = nowhere(&mut clicked);
            down(&mut clicked, at, 2_000);
            let on = clicked.selection.waits();
            if on.is_none() {
                tapped.input(Input::Tap { col, row }, 2_000);
            }
            // A redraw comes in between.
            for screen in [&mut tapped, &mut clicked] {
                screen.frame();
                screen.settle(2_020);
            }
            if on.is_some() {
                tapped.input(Input::Tap { col, row }, 2_080);
            }
            // A hand isn't still. Whoever slides off a button can come back.
            let (over, end) = match on {
                Some(On::Button) => (nowhere, at),
                _ => ((col + 1, row), (col + 1, row)),
            };
            drag(&mut clicked, over, 2_040);
            up(&mut clicked, end, 2_080);
            rows += usize::from(on == Some(On::Words));
            buttons += usize::from(on == Some(On::Button));
            let name = format!("{cols}x{high} at {at:?}, on {on:?}");
            assert_eq!(state(&mut clicked), state(&mut tapped), "{name}");
        }
    }
    assert!(rows > 20, "only {rows} rows waited for the button");
    assert!(buttons > 20, "only {buttons} buttons waited for it");
}

// [screen.tap] [screen.select]
#[test]
fn a_press_changes_nothing_until_the_button_goes_up_in_the_same_place() {
    let mut buttons = 0;
    for (cols, high) in [(40, 24), (80, 48), (164, 48)] {
        for in_field in [false, true] {
            let mut screen = opened(sample::busy(), true, cols, high);
            let screen = &mut screen;
            // What is selected already stays, too, and so do the words about it.
            if in_field {
                screen.input(Input::Paste("Fix the upload".into()), 1_000);
                key(screen, Code::All, false, 2_000);
            } else {
                let words = cells(screen, Region::Main, "Rotate the");
                select(screen, words, 2_000);
                assert_eq!(copied(screen), ["Rotate the"]);
            }
            assert_ne!(lit(screen), "");
            let nowhere = nowhere(screen);
            let hits = hits(screen);
            let before = (state(screen), lit(screen));
            let mut ms = 3_000;
            for (n, at) in hits.iter().enumerate() {
                ms += 1_000;
                // Every other drag ends on the next button, and the rest end on none.
                let next = hits[(n + 1) % hits.len()];
                let to = if n % 2 == 0 { nowhere } else { next };
                let name = format!("{cols}x{high} from {at:?} to {to:?}");
                let frame = screen.frame();
                let row = targets::hit(frame, at.0, at.1).map(|hit| hit.row);
                let field = row.and_then(|row| frame.rows[row].tap.as_ref());
                if field.and_then(Field::row_of).is_some() {
                    continue;
                }
                down(screen, *at, ms);
                let on = screen.selection.waits();
                assert!(on.is_some(), "{name}");
                assert_eq!((state(screen), lit(screen)), before, "{name}");
                if on == Some(On::Button) {
                    drag(screen, to, ms + 100);
                    up(screen, to, ms + 200);
                    buttons += 1;
                } else {
                    // A drag from here selects. This one goes on for long, and nobody saw the
                    // end of it.
                    let (col, row) = nowhere;
                    screen.input(Input::Point { col, row }, ms + 500);
                }
                let kept = screen.frame().clone();
                screen.stale = true;
                assert_eq!(&kept, screen.frame(), "{name}");
                assert_eq!((state(screen), lit(screen)), before, "{name}");
            }
        }
    }
    assert!(buttons > 40, "only {buttons} buttons waited for it");
}

// [screen.tap]
#[test]
fn whoever_slides_off_an_answer_has_not_given_it() {
    let asks = |screen: &mut Screen| {
        let effects = screen.effects().into_iter();
        let asked = effects.filter_map(|effect| match effect {
            Effect::Ask(_, HomeRequest::Answer { given, .. }) => Some(given),
            _ => None,
        });
        asked.collect::<Vec<_>>()
    };
    let allow = [Given::One("allow_once".into())];
    for cols in [40, 80, 164] {
        let made = || {
            let mut screen = opened(sample::busy(), true, cols, 48);
            let (at, last) = cells(&mut screen, Region::Main, "Allow once");
            let (other, _) = cells(&mut screen, Region::Main, "Reject");
            asks(&mut screen);
            (screen, at, last, other)
        };
        let (mut screen, at, last, _) = made();
        down(&mut screen, at, 10_000);
        screen.settle(10_500);
        assert_eq!(asks(&mut screen), [], "{cols}");
        drag(&mut screen, last, 10_600);
        up(&mut screen, last, 10_700);
        assert_eq!(asks(&mut screen), allow, "{cols}");

        for to in [(0, 0), made().3, (at.0, at.1 + 3)] {
            let (mut screen, at, ..) = made();
            down(&mut screen, at, 10_000);
            drag(&mut screen, to, 10_100);
            up(&mut screen, to, 10_200);
            assert_eq!(asks(&mut screen), [], "{cols} to {to:?}");
            // The steps on the way can be missing.
            down(&mut screen, at, 11_000);
            up(&mut screen, to, 11_100);
            assert_eq!(asks(&mut screen), [], "{cols} to {to:?}");
        }

        // When the end of a click is lost, the pointer has to be on the button soon after it.
        for (to, moved, given) in [
            (at, 10_200, &allow[..]),
            ((0, 0), 10_200, &[]),
            (at, 10_500, &[]),
        ] {
            let (mut screen, at, ..) = made();
            down(&mut screen, at, 10_000);
            let (col, row) = to;
            screen.input(Input::Point { col, row }, moved);
            assert_eq!(asks(&mut screen), given, "{cols} to {to:?} at {moved}");
        }
    }
}

/// A computer that needs as long as the test to add a login.
#[derive(Debug)]
struct Slow(Mutex<Receiver<()>>);

impl Computer for Slow {
    fn look(&self, report: &mut dyn FnMut(Here) -> bool) {
        report(computer(false));
    }

    fn add(&self, _: &[Client]) -> Result<(), String> {
        self.0.lock().unwrap().recv().map_err(|end| end.to_string())
    }

    fn sign_in(&self, _: Client) -> Result<(), String> {
        Ok(())
    }

    fn show_page(&self, _: Program) -> Result<(), String> {
        Ok(())
    }

    fn lacks_key(&self) -> bool {
        false
    }

    fn add_key(&self) -> Result<(), String> {
        Ok(())
    }
}

// [screen.tap] [screen.select]
#[test]
fn a_word_that_is_a_button_can_be_slid_off_even_if_its_row_does_the_same() {
    /// The word, the widths that show it, and a screen of this width.
    type Case<'a> = (&'a str, &'a [u16], &'a dyn Fn(u16) -> Screen);
    let with = |part: FirstRun, home: Home, login, cols| {
        let mut screen = opened(home.clone(), login, cols, 48);
        screen.parts[Which::Setup as usize] = Box::new(part);
        screen.daemon(all(home), 100);
        screen.frame();
        screen
    };
    let working = RefCell::new(Vec::new());
    let first = |cols| {
        let ((end, ended), (wake, woken)) = (channel(), channel());
        working.borrow_mut().push(end);
        let wake = move || {
            let _ = wake.send(());
        };
        let part = FirstRun::new(Arc::new(Slow(Mutex::new(ended))), wake);
        woken.recv_timeout(Duration::from_secs(10)).unwrap();
        with(part, sample::first_run(), false, cols)
    };
    let local = |cols| {
        let model = LocalModelInfo {
            id: "qwen3.5:9b".into(),
            size_bytes: 6_550_825_550,
            loaded: false,
        };
        let state = LocalState {
            status: OllamaStatus::Running,
            installed: vec![model],
            ..LocalState::default()
        };
        let part = FirstRun::showing_local(computer(true), state);
        let mut screen = with(part, sample::quiet(), true, cols);
        press(&mut screen, Code::F4, 1_000);
        press(&mut screen, Code::Char('l'), 2_000);
        screen
    };
    let models = |cols| {
        let mut screen = opened(sample::busy(), true, cols, 48);
        press(&mut screen, Code::Tab, 1_000);
        press(&mut screen, Code::Right, 2_000);
        screen
    };
    let cases: [Case; 4] = [
        ("Add", &[40, 80, 164], &first),
        ("Use", &[40, 80, 164], &local),
        ("Download", &[40, 80, 164], &local),
        ("Set Claude default", &[40], &models),
    ];
    for (word, widths, made) in cases {
        for cols in widths {
            let name = format!("{word} at {cols}");
            let (mut slid, mut tapped) = (made(*cols), made(*cols));
            let (at, last) = button(&mut slid, word);
            let before = (state(&mut slid), lit(&mut slid));
            state(&mut tapped);
            let nowhere = nowhere(&mut slid);
            for (n, (from, steps)) in [(at, true), (last, true), (at, false)].iter().enumerate() {
                let ms = 10_000 + 1_000 * n as u64;
                down(&mut slid, *from, ms);
                assert_eq!(slid.selection.waits(), Some(On::Button), "{name}");
                // The steps on the way can be missing.
                if *steps {
                    drag(&mut slid, nowhere, ms + 100);
                }
                up(&mut slid, nowhere, ms + 200);
                assert_eq!((state(&mut slid), lit(&mut slid)), before, "{name}");
            }
            // A click on it still does what a click on its row does.
            click(&mut slid, at, 20_000);
            let (col, row) = at;
            tapped.input(Input::Tap { col, row }, 20_080);
            let after = state(&mut slid);
            assert_ne!(after, before.0, "{name}");
            assert_eq!(after, state(&mut tapped), "{name}");
        }
    }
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
    assert_eq!(opens(&mut screen).as_deref(), Some(SESSION));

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
    for (released, opens_then) in [(2_100, Some(SESSION)), (2_500, None)] {
        let (mut screen, (col, row)) = made();
        screen.daemon(all(fewer.clone()), 2_000);
        screen.prepare();
        screen.input_at(Input::Press { col, row }, 2_020, 2_010);
        screen.shown(2_030);
        screen.input_at(Input::Release { col, row }, released, released);
        assert_eq!(opens(&mut screen).as_deref(), opens_then, "{released}");
    }

    // Holding it on a row that has just come gives nobody the time to read it.
    for (pressed, opens_then) in [(3_100, None), (3_500, Some(SESSION))] {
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
    for (moved, opens) in [(20_200, Some(SESSION)), (21_000, None)] {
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

// [screen.foot] [screen.select]
#[test]
fn the_last_row_says_what_esc_does_next() {
    for cols in [104, 156, 240] {
        for typed in [true, false] {
            let mut screen = pinned(true, cols);
            let screen = &mut screen;
            screen.input(Input::Paste("Draft".into()), 1_000);
            assert!(text(screen).contains("Esc Back"), "{cols}");
            if typed {
                key(screen, Code::All, false, 2_000);
            } else {
                let words = cells(screen, conversation(cols), "holds the lock");
                select(screen, words, 2_000);
            }
            let shown = text(screen);
            assert!(shown.contains("Esc Deselect"), "{cols}\n{shown}");
            assert!(!shown.contains("Esc Back"), "{cols}\n{shown}");
            press(screen, Code::Esc, 3_000);
            assert!(text(screen).contains("Esc Back"), "{cols}");
            press(screen, Code::Esc, 4_000);
            assert_eq!(screen.reading_session(), None, "{cols}");
        }
    }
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
    // How many cells and rows it slips, after how long, and whether that is still a click.
    for (across, below, after, click) in [
        (3, 0, 80, true),
        (4, 0, 80, false),
        (1, 0, 300, true),
        (2, 0, 300, false),
        (0, 1, 80, true),
        (0, 1, 160, true),
        (1, 1, 390, true),
        (0, 1, 450, false),
        (0, 2, 80, false),
    ] {
        let mut screen = opened(sample::busy(), true, 80, 48);
        let screen = &mut screen;
        let (at, _) = cells(screen, Region::Tiles, TITLE);
        let to = (at.0 + across, at.1 + below);
        down(screen, at, 20_000);
        drag(screen, to, 20_000 + after);
        up(screen, to, 20_005 + after);
        let name = format!("{across} cells and {below} rows after {after} ms");
        assert_eq!(screen.reading_session().is_some(), click, "{name}");
        let copies = copied(screen);
        assert_eq!(copies.len(), usize::from(!click), "{name}");
        if let Some(copy) = copies.first() {
            let (line, _) = copy.split_once('\n').unwrap_or((copy, ""));
            let end = if below == 0 {
                usize::from(across) + 1
            } else {
                TITLE.len()
            };
            assert!(line.starts_with(&TITLE[..end]), "{name}: {line:?}");
            assert!(below > 0 || line.len() == end, "{name}: {line:?}");
        }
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
    assert_eq!(screen.reading_session(), Some(SESSION));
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
    let answer = "It has one thing on it.\n\nKeep the old name, so that nobody's link breaks.";
    let mut home = sample::busy();
    home.needs.retain(|need| need.reply == Reply::Text);
    home.needs.truncate(1);
    for cols in [40, 80, 164] {
        let mut screen = opened(home.clone(), true, cols, 48);
        let screen = &mut screen;
        press(screen, Code::Down, 1_000);
        screen.input(Input::Paste(answer.into()), 2_000);
        let (from, _) = cells(screen, Region::Main, "Name the new");
        let (_, to) = cells(screen, Region::Main, "link breaks.");
        assert!(to.1 >= from.1 + 4, "{cols}\n{}", text(screen));
        select(screen, (from, to), 20_000);
        let copied = copied(screen);
        let lines = format!("\n{answer}");
        assert!(copied[0].ends_with(&lines), "{cols}: {copied:?}");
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
    let (start, number) = top(screen);
    assert_eq!(number, 0);
    let (from, _) = cells(screen, Region::Main, "line 003");
    down(screen, from, 10_000);
    // The last row of the screen is below the text, so the next ones come at their own pace.
    drag(screen, (from.0, 38), 10_300);
    // The first drag can scroll the summary above line 000 out of sight.
    let first = top(screen);
    let moved = u32::from(start - first.0) + first.1;
    assert!((1..=5).contains(&moved), "{first:?}");
    drag(screen, (from.0 + 1, 38), 10_310);
    assert_eq!(top(screen), first);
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
