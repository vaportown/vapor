// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting text on the whole screen, with real parts and made-up data.

use super::*;
use crate::cursor::Field;
use unicode_width::UnicodeWidthStr;

pub(super) type Cell = (u16, u16);

/// Each place where a person writes, with the text cursor in an empty field. A new one belongs
/// in this list.
fn fields() -> Vec<(&'static str, Screen)> {
    let find = Key {
        ctrl: true,
        ..Key::plain(Code::Char('f'))
    };
    let mut fields = Vec::new();
    let mut add = |name, screen: Screen, ways: &[Input]| {
        let mut screen = screen;
        for (ms, way) in (1..).map(|n| n * 1_000).zip(ways) {
            screen.frame();
            screen.shown(ms - 1_000);
            screen.input(way.clone(), ms);
        }
        fields.push((name, screen));
    };
    let prompt = || opened(sample::quiet(), true, 80, 40);
    add("the prompt", prompt(), &[]);

    let mut screen = prompt();
    let folder = tap_words(screen.frame(), "src/").unwrap();
    add("the folders", screen, &[folder]);

    let mut home = sample::quiet();
    sample::name_models(&mut home);
    let mut screen = opened(home, true, 80, 40);
    press(&mut screen, Code::Tab, 0);
    let search = tap_words(screen.frame(), "Search OpenRouter").unwrap();
    add("the models of OpenRouter", screen, &[search]);

    let mut home = sample::busy();
    home.needs.clear();
    add(
        "the search",
        opened(home, true, 80, 40),
        &[Input::Key(find)],
    );

    let mut home = sample::quiet();
    let questions = sample::busy().needs.into_iter();
    home.needs = questions
        .filter(|n| n.reply == Reply::Text)
        .take(1)
        .collect();
    let down = Input::Key(Key::plain(Code::Down));
    let asked = || opened(home.clone(), true, 80, 40);
    add("an answer", asked(), &[down.clone(), pressed('x'), back()]);

    // The question changes while its answer is on the way, so the words come back.
    let mut screen = asked();
    screen.frame();
    screen.shown(0);
    screen.input(down, 1_000);
    screen.input(pressed('x'), 1_100);
    screen.effects();
    screen.input(Input::Key(Key::plain(Code::Enter)), 1_200);
    let sent = screen
        .effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Ask(number, HomeRequest::Answer { .. }) => Some(number),
            _ => None,
        });
    let mut later = home.clone();
    later.version += 1;
    later.needs.clear();
    screen.daemon(all(later), 1_300);
    let changed = HomeReply::Refused {
        why: Refusal::Changed,
        say: "It changed.".into(),
    };
    screen.daemon(FromDaemon::Reply(sent.unwrap(), changed), 1_400);
    add("an answer that came back", screen, &[back()]);

    add("a reply", replies::pinned(true, 80), &[]);
    add("a reply in a narrow pane", replies::pinned(true, 40), &[]);
    add(
        "a reply beside the sessions",
        replies::pinned(true, 360),
        &[],
    );
    fields
}

fn pressed(letter: char) -> Input {
    Input::Key(Key::plain(Code::Char(letter)))
}

fn back() -> Input {
    Input::Key(Key::plain(Code::Backspace))
}

/// The rows of the field with the text cursor, each with its cells as text.
fn rows(screen: &mut Screen) -> Vec<(Row, Vec<char>)> {
    let shown = text(screen);
    let rows = &screen.frame().rows;
    let typed = rows.iter().find(|row| row.cursor.is_some()).unwrap();
    // A question stands in the same item as its answer, and can have the same words.
    let written = |row: &&Row| row.tap.as_ref().and_then(Field::row_of).is_some();
    let rows = rows.iter().filter(|row| row.item() == typed.item());
    let rows = rows.filter(written);
    let rows = rows.map(|row| {
        let cells = shown.lines().nth(row.y.into()).unwrap_or_default().chars();
        (row.clone(), cells.collect())
    });
    rows.collect()
}

/// The first and the last cell of these words in the field.
fn cells(screen: &mut Screen, words: &str) -> (Cell, Cell) {
    let rows = rows(screen);
    let find = |(row, cells): &(Row, Vec<char>)| {
        let line: String = cells.iter().collect();
        let at = line.find(words)?;
        let from = line[..at].chars().count() as u16;
        Some(((from, row.y), (from + words.len() as u16 - 1, row.y)))
    };
    let found = rows.iter().find_map(find);
    found.unwrap_or_else(|| panic!("no {words:?} in {}", text(screen)))
}

/// The letters on the shade of a selection, with a bar between two rows.
fn marked(screen: &mut Screen) -> String {
    let rows = rows(screen).into_iter().filter_map(|(row, cells)| {
        let part = row.selected?;
        let cell = |x: u16| cells.get(usize::from(x)).copied().unwrap_or(' ');
        Some(part.map(cell).collect::<String>())
    });
    rows.collect::<Vec<_>>().join("|")
}

pub(super) fn down(screen: &mut Screen, (col, row): Cell, ms: u64) {
    screen.input(Input::Press { col, row }, ms);
}

pub(super) fn drag(screen: &mut Screen, (col, row): Cell, ms: u64) {
    screen.input(Input::Drag { col, row }, ms);
}

pub(super) fn up(screen: &mut Screen, (col, row): Cell, ms: u64) {
    screen.input(Input::Release { col, row }, ms);
}

/// From the first to the last cell of these words, as a hand does it.
fn select(screen: &mut Screen, words: &str, ms: u64) {
    let (from, to) = cells(screen, words);
    down(screen, from, ms);
    drag(screen, to, ms + 200);
    up(screen, to, ms + 250);
}

/// What the screen put on the clipboard since the last time.
pub(super) fn copied(screen: &mut Screen) -> Vec<String> {
    screen.frame();
    let copies = screen
        .effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Copy(text) => Some(text),
            _ => None,
        });
    copies.collect()
}

pub(super) fn key(screen: &mut Screen, code: Code, ctrl: bool, ms: u64) {
    screen.input(
        Input::Key(Key {
            ctrl,
            ..Key::plain(code)
        }),
        ms,
    );
}

/// Taps these words in the last row, or in the row of buttons below a reply.
fn tap_key(screen: &mut Screen, words: &str, ms: u64) {
    screen.frame();
    screen.shown(ms - HOLD);
    let tap = tap_words(screen.frame(), words);
    let Some(Input::Tap { col, row }) = tap else {
        panic!("no {words:?} in {}", text(screen));
    };
    down(screen, (col + 1, row), ms);
    up(screen, (col + 1, row), ms + 80);
}

// [screen.select] [screen.tap]
#[test]
fn every_field_selects_copies_cuts_and_puts_back_in_the_same_way() {
    const TEXT: &str = "fix the upload";
    for (name, mut screen) in fields() {
        let screen = &mut screen;
        screen.input(Input::Paste(TEXT.into()), 10_000);
        assert_eq!(marked(screen), "", "{name}");

        // The letters under both ends of a drag are in it, and the row below says so.
        select(screen, "the upload", 11_000);
        assert_eq!(marked(screen), "the upload", "{name}");
        let says = |screen: &mut Screen, words: &str| {
            let shown = text(screen);
            assert!(shown.contains(words), "{name}: {words}\n{shown}");
        };
        says(screen, "10 letters selected");
        assert_eq!(copied(screen), NONE, "{name}");

        // Ctrl+C copies it and is done.
        key(screen, Code::Char('c'), true, 12_000);
        assert_eq!(copied(screen), ["the upload"], "{name}");
        assert_eq!(marked(screen), "", "{name}");
        says(screen, "Copied 10 letters");
        says(screen, TEXT);

        // A double click takes the word, and Cmd+C or a tap on the words below copies it, too.
        let (at, _) = cells(screen, "the");
        for ms in [13_000, 13_150] {
            down(screen, at, ms);
            up(screen, at, ms + 60);
        }
        assert_eq!(marked(screen), "the", "{name}");
        key(screen, Code::Copy, false, 13_500);
        assert_eq!(copied(screen), ["the"], "{name}");
        assert_eq!(marked(screen), "the", "{name}");
        let narrow = screen.cols < 46;
        let (copy, cut) = match name {
            _ if narrow => ("Copy", "Cut"),
            _ if name.starts_with("a reply") => ("Ctrl+C Copy", "Ctrl+X Cut"),
            _ => ("Ctrl+C copy", "Ctrl+X cut"),
        };
        // What was copied stands there until the next key.
        key(screen, Code::Left, false, 13_600);
        select(screen, "the", 14_000);
        tap_key(screen, copy, 15_000);
        assert_eq!(copied(screen), ["the"], "{name}");

        // Cut it, and Ctrl+Y puts it where the cursor is.
        tap_key(screen, cut, 16_000);
        assert_eq!(copied(screen), ["the"], "{name}");
        says(screen, "fix  upload");
        says(screen, "Cut 3 letters");
        key(screen, Code::Char('y'), true, 17_000);
        says(screen, TEXT);
        assert_eq!(copied(screen), NONE, "{name}");

        // Twice Ctrl+A is all of it, and Esc only drops that.
        key(screen, Code::Char('a'), true, 18_000);
        key(screen, Code::Char('a'), true, 18_100);
        assert_eq!(marked(screen), TEXT, "{name}");
        key(screen, Code::Esc, false, 18_200);
        assert_eq!(marked(screen), "", "{name}");
        says(screen, TEXT);

        // The next letter takes its place.
        key(screen, Code::All, false, 19_000);
        screen.input(pressed('n'), 19_100);
        let left = rows(screen).iter().any(|(_, cells)| {
            let line: String = cells.iter().collect();
            line.contains(" n ") || line.ends_with(" n")
        });
        assert!(left, "{name}\n{}", text(screen));
        key(screen, Code::Char('z'), true, 19_200);
        says(screen, TEXT);
        assert_eq!(copied(screen), NONE, "{name}");
    }
}

/// The first and the last cell of these words, wherever the screen shows them.
fn found(screen: &mut Screen, words: &str) -> (Cell, Cell) {
    let shown = text(screen);
    let find = |(y, line): (usize, &str)| {
        let from = line[..line.find(words)?].width() as u16;
        Some((
            (from, y as u16),
            (from + words.width() as u16 - 1, y as u16),
        ))
    };
    let found = shown.lines().enumerate().find_map(find);
    found.unwrap_or_else(|| panic!("no {words:?} in {shown}"))
}

/// Phones, ordinary windows, and big ones.
const SIZES: [Cell; 8] = [
    (40, 24),
    (60, 30),
    (80, 24),
    (99, 82),
    (104, 39),
    (156, 82),
    (315, 87),
    (360, 93),
];

// [screen.select] [prompt.models]
#[test]
fn a_long_draft_stays_while_it_gets_another_model() {
    for (cols, rows) in SIZES {
        let mut screen = opened(sample::quiet(), true, cols, rows);
        let screen = &mut screen;
        for n in 0..45 {
            // Short ones don't fold.
            let line = if n == 0 { "" } else { "\n" };
            screen.input(Input::Paste(format!("{line}row {n:02}")), 1_000);
        }
        let model = |screen: &Screen| screen.saved_parts()["prompt"]["pick"].clone();
        let (written, first) = (draft(screen), model(screen));
        press(screen, Code::Tab, 2_000);
        let shown = text(screen);
        assert!(
            shown.contains("MODELS") && shown.contains("row 44"),
            "{cols}x{rows}\n{shown}"
        );
        assert!(
            tap_words(screen.frame(), "keep").is_some(),
            "{cols}x{rows}\n{shown}"
        );
        press(screen, Code::Right, 3_000);
        press(screen, Code::Tab, 4_000);
        assert_eq!(draft(screen), written, "{cols}x{rows}");
        assert_ne!(model(screen), first, "{cols}x{rows}\n{shown}");
        // The letters go on where they were, with the other model.
        let second = model(screen);
        screen.input(pressed('x'), 5_000);
        assert_eq!(draft(screen), format!("{}x", written.as_str().unwrap()));
        // So does a key that only moves the cursor in the text, straight from the list.
        press(screen, Code::Tab, 6_000);
        for ms in [7_000, 7_100] {
            key(screen, Code::Char('a'), true, ms);
        }
        assert_eq!(model(screen), second);
        let shown = text(screen);
        assert!(
            shown.contains("45 lines selected") && marked(screen).contains("row 4"),
            "{shown}"
        );
    }
}

// [screen.select] [screen.tap]
#[test]
fn a_press_that_moves_the_text_goes_on_from_its_letter() {
    for (cols, rows) in SIZES {
        for way in [Code::Tab, Code::Down] {
            let mut screen = opened(sample::busy(), true, cols, rows);
            let screen = &mut screen;
            screen.frame();
            screen.input(
                Input::Paste("with a green one\nmix quartz lamps".into()),
                1_000,
            );
            press(screen, way, 2_000);
            screen.shown(2_000);
            let (from, to) = found(screen, "quartz lamps");
            down(screen, from, 4_000);
            drag(screen, to, 4_300);
            up(screen, to, 4_400);
            assert_eq!(
                marked(screen),
                "quartz lamps",
                "{cols}x{rows} {way:?}\n{}",
                text(screen)
            );
        }
    }
}

// [screen.select]
#[test]
fn a_pointer_that_slips_selects_nothing_and_a_wheel_ends_the_press() {
    for (name, mut screen) in fields() {
        let screen = &mut screen;
        screen.input(Input::Paste("fix the upload".into()), 10_000);
        let (at, _) = cells(screen, "upload");
        let next = (at.0 + 1, at.1);
        down(screen, at, 11_000);
        drag(screen, next, 11_060);
        up(screen, next, 11_090);
        assert_eq!(marked(screen), "", "{name}");
        screen.input(pressed('x'), 12_000);
        // Whoever holds it there for longer means both letters.
        let (at, _) = cells(screen, "xupload");
        let next = (at.0 + 1, at.1);
        down(screen, at, 13_000);
        drag(screen, next, 13_200);
        up(screen, next, 13_300);
        assert_eq!(marked(screen), "xu", "{name}");

        down(screen, at, 14_000);
        let (col, row) = at;
        screen.input(Input::Wheel { by: 1, col, row }, 14_100);
        screen.input(Input::Wheel { by: -1, col, row }, 14_200);
        drag(screen, (at.0 + 4, at.1), 14_400);
        assert_eq!(marked(screen), "", "{name}");
    }
}

// [screen.select]
#[test]
fn a_pointer_beyond_the_text_brings_the_next_rows_at_their_own_pace() {
    let mut screen = opened(sample::quiet(), true, 80, 30);
    let screen = &mut screen;
    let lines: Vec<String> = (0..60).map(|n| format!("row {n:02}")).collect();
    for line in &lines {
        screen.input(Input::Paste(format!("{line}\n")), 1_000);
    }
    let top = |screen: &mut Screen| {
        let (row, cells) = rows(screen).remove(0);
        let line: String = cells.iter().collect();
        let number = line.split_once("row ").map(|(_, number)| number.trim());
        let number = number.and_then(|number| number.parse::<u16>().ok());
        (row.y, number.unwrap_or_else(|| panic!("{line}")))
    };
    let (from, _) = cells(screen, "row 59");
    down(screen, from, 2_000);
    let (y, first) = top(screen);
    drag(screen, (from.0, y - 1), 2_300);
    assert_eq!(top(screen), (y, first - 1));
    // However much it moves out there, the next one takes its time.
    for (col, ms) in [(from.0 + 1, 2_310), (from.0 + 2, 2_350)] {
        drag(screen, (col, y - 1), ms);
        assert_eq!(top(screen), (y, first - 1));
    }
    assert_eq!(screen.selection.wake_at(), Some(2_360));
    screen.settle(2_360);
    assert_eq!(top(screen), (y, first - 2));
    // They come until there are none.
    let mut times = 0;
    while let Some(due) = screen.selection.wake_at() {
        screen.settle(due);
        screen.frame();
        times += 1;
        assert!(times < 60);
    }
    assert_eq!(top(screen), (y, 0));
    up(screen, (from.0, y - 1), 9_000);
    key(screen, Code::Copy, false, 9_500);
    assert_eq!(copied(screen), [format!("{}\nr", lines[..59].join("\n"))]);
    // Further out, more of them come at once.
    let (from, _) = cells(screen, "row 00");
    down(screen, from, 12_000);
    drag(screen, (from.0, 29), 12_300);
    assert_eq!(top(screen), (y, 5));
    screen.settle(12_360);
    assert_eq!(top(screen), (y, 10));
}

// [screen.select]
#[test]
fn ctrl_c_copies_the_selection_then_clears_the_prompt_and_then_quits() {
    let mut screen = opened(sample::quiet(), true, 80, 30);
    let screen = &mut screen;
    screen.input(Input::Paste("fix the upload".into()), 1_000);
    key(screen, Code::All, false, 2_000);
    let mut copy = |ms| {
        key(screen, Code::Char('c'), true, ms);
        screen.frame();
        let (mut copies, mut ends) = (0, 0);
        for effect in screen.effects() {
            copies += u32::from(matches!(effect, Effect::Copy(_)));
            ends += u32::from(matches!(effect, Effect::End(_)));
        }
        (copies, ends, draft(screen).as_str().unwrap().to_owned())
    };
    assert_eq!(copy(3_000), (1, 0, "fix the upload".into()));
    assert_eq!(copy(4_000), (0, 0, String::new()));
    assert_eq!(copy(5_000), (0, 0, String::new()));
    assert_eq!(copy(5_500), (0, 1, String::new()));
}

pub(super) const NONE: [&str; 0] = [];
