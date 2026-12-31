// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] Selecting text on the whole screen, with real parts and made-up data.

use super::*;
use crate::cursor::Field;
use unicode_width::UnicodeWidthStr;
use vapor_proto::home::Room;

pub(super) type Cell = (u16, u16);

/// Each place where a person writes, with the text cursor in an empty field. A new one belongs
/// in this list. The rows below a session are no [`Screen`] and have a test of their own,
/// `own_words_are_selected_copied_and_cut_as_in_every_field`.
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
    let find = [Input::Key(find)];
    add("the search", opened(home.clone(), true, 80, 40), &find);
    add("the search above tiles", opened(home, true, 164, 48), &find);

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
        // Other columns can have the same words.
        let own = row.margins.from..row.margins.end();
        let cells = (0..).zip(cells);
        let cells = cells.map(|(x, letter)| if own.contains(&x) { letter } else { ' ' });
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
        key(screen, Code::Char('y'), true, 12_200);
        says(screen, "the uploadthe upload");
        key(screen, Code::Char('z'), true, 12_400);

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
        key(screen, Code::End, false, 13_600);
        select(screen, "the", 14_000);
        tap_key(screen, copy, 15_000);
        assert_eq!(copied(screen), ["the"], "{name}");

        // Cut it, and Ctrl+Y puts it where the cursor is.
        tap_key(screen, cut, 16_000);
        assert_eq!(copied(screen), ["the"], "{name}");
        says(screen, "fix  upload");
        says(screen, "Cut 3 letters");
        // Once more by mistake takes nothing, and the cursor stays in this field.
        key(screen, Code::Char('x'), true, 16_500);
        says(screen, "fix  upload");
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

        // Right after a drag, a press is a first click. It takes no word.
        let (from, to) = cells(screen, "the");
        down(screen, from, 18_400);
        drag(screen, to, 18_500);
        up(screen, to, 18_550);
        down(screen, from, 18_700);
        up(screen, from, 18_750);
        assert_eq!(marked(screen), "", "{name}");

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

        // Home and End, or Cmd with an arrow, go to the ends of the line.
        for (ms, code, letter) in [(20_000, Code::Home, 'a'), (21_000, Code::End, 'z')] {
            key(screen, code, false, ms);
            screen.input(pressed(letter), ms + 100);
        }
        says(screen, &format!("a{TEXT}z"));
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
            tap_words(screen.frame(), "choose").is_some(),
            "{cols}x{rows}\n{shown}"
        );
        press(screen, Code::Right, 3_000);
        press(screen, Code::Enter, 4_000);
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
            shown.contains("45 lines") && marked(screen).contains("row 4"),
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
fn a_pointer_that_slips_selects_nothing_and_the_wheel_ends_no_drag() {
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
        assert_eq!(marked(screen), "xuplo", "{name}");
        up(screen, (at.0 + 4, at.1), 14_500);
        // A second click in the same place would mean another word by now.
        let (at, _) = cells(screen, "fix");
        for ms in [16_000, 16_200] {
            down(screen, at, ms);
            up(screen, at, ms + 50);
            screen.input(Input::Wheel { by: 0, col, row }, ms + 100);
        }
        assert_eq!(marked(screen), "", "{name}");
    }

    // In a short window the queue scrolls under a pointer that rests, and the selection goes on
    // to where that is.
    let mut home = sample::busy();
    home.needs.retain(|need| need.reply == Reply::Text);
    let mut screen = opened(home, true, 80, 12);
    let screen = &mut screen;
    press(screen, Code::Down, 1_000);
    screen.input(Input::Paste("one\ntwo\nthree\nfour".into()), 1_500);
    let (at, _) = cells(screen, "one");
    let (_, (col, row)) = cells(screen, "two");
    down(screen, at, 2_000);
    drag(screen, (col, row), 2_200);
    assert_eq!(cells(screen, "three").0.1, row + 1);
    screen.input(Input::Wheel { by: 1, col, row }, 2_300);
    assert_eq!(cells(screen, "three").0.1, row);
    up(screen, (col, row), 2_600);
    key(screen, Code::Copy, false, 4_000);
    assert_eq!(copied(screen), ["one\ntwo\nthr"]);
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

// [screen.select] [prompt.models]
#[test]
fn a_selection_ends_when_the_models_open_and_ctrl_c_closes_them_first() {
    let mut screen = opened(sample::quiet(), true, 80, 30);
    let screen = &mut screen;
    screen.input(Input::Paste("fix the upload".into()), 1_000);
    key(screen, Code::All, false, 2_000);
    assert_eq!(marked(screen), "fix the upload");
    press(screen, Code::Tab, 3_000);
    assert!(text(screen).contains("MODELS"));
    for (ms, left) in [(4_000, "fix the upload"), (5_000, "")] {
        key(screen, Code::Char('c'), true, ms);
        assert!(!text(screen).contains("MODELS"));
        assert_eq!((copied(screen).len(), draft(screen)), (0, left.into()));
        assert_eq!(marked(screen), "");
    }
}

// [screen.select] [prompt.models]
#[test]
fn a_drag_over_the_draft_above_the_openrouter_search_selects_in_the_draft() {
    let mut home = sample::quiet();
    sample::name_models(&mut home);
    let mut screen = opened(home, true, 80, 40);
    let screen = &mut screen;
    screen.input(Input::Paste("fix the upload".into()), 1_000);
    press(screen, Code::Tab, 2_000);
    let search = tap_words(screen.frame(), "Search OpenRouter").unwrap();
    screen.input(search, 3_000);
    screen.input(Input::Paste("quick coder".into()), 4_000);
    for (words, back, ms) in [("quick", false, 5_000), ("the upload", true, 7_000)] {
        let (from, to) = found(screen, words);
        down(screen, from, ms);
        drag(screen, to, ms + 200);
        assert_eq!(marked(screen), words);
        up(screen, to, ms + 300);
        key(screen, Code::Copy, false, ms + 1_000);
        assert_eq!(copied(screen), [words]);
        // A press on the draft goes back to it.
        assert_eq!(
            !text(screen).contains("quick coder"),
            back,
            "{}",
            text(screen)
        );
    }
    screen.input(pressed('x'), 9_000);
    assert_eq!(draft(screen), "fix x");
}

/// The middle of what a tap on `id` hits, if the screen shows it.
fn button(screen: &mut Screen, id: &str) -> Option<Cell> {
    screen.frame().rows.iter().find_map(|row| {
        let hits = |spot: &&Spot| spot.tap.as_ref().is_some_and(|tap| tap.0 == id);
        let spot = row.spots.iter().find(hits)?;
        Some((spot.x + spot.width / 2, row.y))
    })
}

/// What the screen asked for, except to look at something.
fn asked(effects: Vec<Effect>) -> Vec<Effect> {
    let looks = |effect: &Effect| {
        use vapor_proto::home::SessionInput::Read;
        let look = |request: &HomeRequest| {
            let reads = matches!(
                request,
                HomeRequest::Input {
                    action: Read { .. }
                }
            );
            reads
                || matches!(
                    request,
                    HomeRequest::Look { .. } | HomeRequest::FindClosed { .. }
                )
        };
        matches!(effect, Effect::Ask(_, request) if look(request))
            || matches!(effect, Effect::Copy(_))
    };
    effects.into_iter().filter(|e| !looks(e)).collect()
}

// [screen.guard] [screen.select]
#[test]
fn quick_taps_on_the_words_about_a_selection_count_as_one() {
    let word = Key {
        ctrl: true,
        shift: true,
        ..Key::plain(Code::Left)
    };
    let ids = ["selection/copy", "selection/cut", "selection/back"];
    let mut tried = std::collections::BTreeSet::new();
    let mut widths = std::collections::BTreeSet::new();
    // Each field gets each button in a narrow pane and in a wide one.
    for (n, cols) in [24, 40, 60, 80, 120, 240].into_iter().enumerate() {
        for (field, (name, mut screen)) in fields().into_iter().enumerate() {
            let id = ids[(n + field) % ids.len()];
            let screen = &mut screen;
            screen.resize(cols, 40);
            screen.input(Input::Paste("fix the upload".into()), 10_000);
            screen.input(Input::Key(word), 10_500);
            if id == "selection/back" {
                key(screen, Code::Cut, false, 11_000);
            }
            screen.frame();
            screen.shown(11_005);
            screen.effects();
            let Some(at) = button(screen, id) else {
                continue;
            };
            tried.insert((name, id));
            widths.insert((cols, id));
            let mut once = None;
            for ms in [12_000, 12_150, 12_300, 12_600] {
                down(screen, at, ms);
                up(screen, at, ms + 40);
                screen.frame();
                screen.shown(ms + 45);
                let asked = asked(screen.effects());
                assert!(asked.is_empty(), "{name}, {cols}, {id}: {asked:?}");
                let now = (screen.saved_parts(), marked(screen));
                let once = once.get_or_insert_with(|| now.clone());
                assert_eq!(*once, now, "{name}, {cols}, {id}");
            }
        }
    }
    // The three replies have no button that puts a cut back.
    assert_eq!(tried.len(), 27, "{tried:?}");
    assert_eq!(widths.len(), 18, "{widths:?}");
}

// [screen.select] [screen.tap]
#[test]
fn a_drag_from_empty_space_reaches_the_word_under_the_pointer() {
    let long: Vec<String> = (0..60).map(|n| format!("w{n:03}")).collect();
    let long = long.join(" ");
    let mut tried = std::collections::BTreeSet::new();
    for n in 0..4 {
        for (field, (name, mut screen)) in fields().into_iter().enumerate() {
            let screen = &mut screen;
            let (n, ms) = (3 * n + field as u16 % 3, 20_000);
            screen.input(Input::Paste(long.clone()), 10_000);
            // Only the next key or press tells the field about this width.
            screen.resize(screen.cols - 7 * (n % 2), 40);
            screen.frame();
            screen.shown(ms - 1_000);
            let last = rows(screen).pop().unwrap().0;
            let empty = (last.start + 5 * (n % 4), last.y + 1 + n / 4);
            down(screen, empty, ms);
            // Something else can stand there, and a search has one row.
            let typing = screen.frame().rows.iter().any(|row| row.cursor.is_some());
            if !typing || rows(screen).len() < 2 {
                continue;
            }
            let (row, line) = rows(screen).swap_remove(1);
            let line: String = line.iter().collect();
            let from = line.find("w0").unwrap();
            let word = &line[from..from + 4];
            let at = (line[..from].width() as u16, row.y);
            drag(screen, at, ms + 300);
            up(screen, at, ms + 400);
            if marked(screen).is_empty() {
                continue;
            }
            tried.insert(name);
            copied(screen);
            key(screen, Code::Char('c'), true, ms + 500);
            let want = &long[long.find(word).unwrap()..];
            assert_eq!(copied(screen), [want], "{name} from {empty:?} to {word}");
            // There is no word on empty space.
            for ms in [ms + 1_500, ms + 1_650] {
                down(screen, empty, ms);
                up(screen, empty, ms + 40);
            }
            assert_eq!(marked(screen), "", "{name} at {empty:?}");
        }
    }
    assert_eq!(tried.len(), 6, "{tried:?}");
}

// [screen.select] [screen.letters]
#[test]
fn command_keys_on_a_list_leave_the_draft_alone() {
    let mut screen = opened(sample::busy(), true, 80, 40);
    let screen = &mut screen;
    screen.input(Input::Paste("fix the upload".into()), 10_000);
    let mut ms = 11_000;
    while screen.focus == Which::Prompt {
        assert!(ms < 20_000, "{}", text(screen));
        press(screen, Code::Down, ms);
        ms += 500;
    }
    let before = (screen.focus, draft(screen));
    for code in [Code::Undo, Code::Erase, Code::All, Code::Copy, Code::Cut] {
        ms += 500;
        key(screen, code, false, ms);
        assert_eq!((screen.focus, draft(screen)), before, "{code:?}");
        assert_eq!(copied(screen), NONE, "{code:?}");
    }
}

/// This session runs somewhere else, or nowhere any more.
fn move_session(screen: &mut Screen, id: &str, place: Place, ms: u64) {
    let mut session = screen.home.session(id).unwrap().clone();
    session.place = place;
    let change = HomeChange {
        version: screen.home.version + 1,
        sessions: vec![session],
        ..HomeChange::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(change))), ms);
}

// [screen.select] [screen.tap] [queue.changed] [sessions.open]
#[test]
fn nothing_reaches_the_draft_that_a_reader_hides() {
    const DRAFT: &str = "Keep this draft";
    for (ended, cols) in [(false, 60), (false, 120), (true, 60), (true, 120)] {
        let id = if ended { "s0" } else { "s2" };
        let mut screen = if ended {
            replies::pinned(true, cols)
        } else {
            opened(sample::busy(), true, cols, 23)
        };
        let screen = &mut screen;
        screen.frame();
        screen.read_session(id.into());
        screen.input(Input::Paste(DRAFT.into()), 1_000);
        // The cursor stands in front, so a stray click beside the text would move it.
        let back = Key {
            shift: true,
            ..Key::plain(Code::Home)
        };
        screen.input(Input::Key(back), 1_100);
        let field = screen.replies.field().unwrap();
        assert_eq!((field.selected(), field.at()), (Some(DRAFT), 0));
        let place = screen.home.session(id).unwrap().place.clone();
        if ended {
            // The session ends while its reply is open.
            move_session(screen, id, Place::Nowhere, 2_000);
        } else {
            let asks = |need: &&Need| need.session.as_deref() == Some(id);
            let version = queue::version(screen.home.needs.iter().find(asks).unwrap());
            screen.read_from(id.into(), Some(version));
        }
        let before = text(screen);
        for hidden in [DRAFT, "selected"] {
            assert!(!before.contains(hidden), "{ended} {cols}\n{before}");
        }

        // Ctrl+A archives a session that has ended.
        let held = if ended { "xkuwyz" } else { "aaxkuwyz" };
        let held = held.chars().map(|letter| (Code::Char(letter), true));
        let plain = [
            Code::All,
            Code::Copy,
            Code::Cut,
            Code::Undo,
            Code::Erase,
            Code::Backspace,
            Code::Char('x'),
        ];
        let keys = held.chain(plain.map(|code| (code, false)));
        let mut acts: Vec<Vec<Input>> = keys
            .map(|(code, ctrl)| {
                let key = Key {
                    ctrl,
                    ..Key::plain(code)
                };
                vec![Input::Key(key)]
            })
            .collect();
        acts.push(vec![Input::Paste("more ".into())]);
        // A click and a drag wherever nothing stands that a tap opens.
        let across = screen.columns.conversation();
        for col in [across.from, across.end() - 1] {
            for row in 0..screen.rows {
                if targets::hit(screen.frame(), col, row).is_none() {
                    let to = (across.from + across.end()) / 2;
                    acts.push(vec![Input::Press { col, row }, Input::Release { col, row }]);
                    acts.push(vec![
                        Input::Press { col, row },
                        Input::Drag { col: to, row },
                        Input::Release { col: to, row },
                    ]);
                }
            }
        }
        let mut ms = 3_000;
        for act in acts {
            ms += 1_000;
            for input in &act {
                screen.input(input.clone(), ms);
            }
            // A drag copies words that stand there, and Esc ends their highlight.
            for words in copied(screen) {
                // The screen draws a heading in capitals.
                let stands = before.to_lowercase().contains(&words.to_lowercase());
                assert!(act.len() == 3 && stands, "{act:?} {words:?}");
                press(screen, Code::Esc, ms + 500);
            }
            assert_eq!(text(screen), before, "{ended} {cols} {act:?}");
        }

        if ended {
            move_session(screen, id, place, ms + 1_000);
        }
        press(screen, Code::Esc, ms + 2_000);
        screen.read_session(id.into());
        let field = screen.replies.field().unwrap();
        assert_eq!((field.text(), field.at()), (DRAFT, 0), "{ended} {cols}");
    }
}

// [screen.select] [prompt.choice]
#[test]
fn a_selection_leaves_what_enter_starts_and_where_in_view() {
    for cols in [36, 40, 48, 60, 80, 92, 96, 120] {
        for rows in [8, 24, 40] {
            let mut screen = opened(sample::quiet(), true, cols, rows);
            let screen = &mut screen;
            screen.input(Input::Paste("fix the upload".into()), 10_000);
            let before = text(screen);
            key(screen, Code::All, false, 11_000);
            let after = text(screen);
            // The smallest panes show the folder again when the selection ends.
            let room = |word| word != "/src" || cols >= 48;
            for word in ["Opus", "/src", "start"] {
                assert!(
                    after.contains(word) || !before.contains(word) || !room(word),
                    "{cols}x{rows} {word}\n{before}\n{after}"
                );
            }
            assert!(after.contains("14 letters"), "{cols}x{rows}\n{after}");
            for id in ["selection/copy", "selection/cut"] {
                assert!(button(screen, id).is_some(), "{cols}x{rows}\n{after}");
            }
        }
    }
}

// [sessions.options] [screen.select]
#[test]
fn a_closed_request_comes_back_with_its_limits_by_a_key_and_by_a_paste() {
    const REQUEST: &str = "Fix the upload";
    let closed_in = |home| {
        let mut screen = opened(home, true, 80, 40);
        let field = serde_json::json!({ "text": REQUEST, "at": REQUEST.len() });
        let saved = serde_json::json!({ "field": field, "from": "old" });
        screen.parts[Which::Prompt as usize].restore(saved);
        screen
    };
    let closed = || closed_in(sample::quiet());
    let marks = |screen: &Screen| screen.saved_parts()["prompt"]["field"]["of"].to_string();
    let was = marks(&closed());
    assert!(was.contains("old"), "{was}");
    let ways = || {
        let y = Key {
            ctrl: true,
            ..Key::plain(Code::Char('y'))
        };
        let text = || REQUEST.to_owned();
        [
            Input::Key(y),
            Input::Paste(text()),
            Input::PasteStopped(text()),
        ]
    };
    for (code, ctrl) in [
        (Code::Char('c'), true),
        (Code::Copy, false),
        (Code::Char('x'), true),
        (Code::Cut, false),
        (Code::Char('k'), true),
    ] {
        for (over, way) in [false, true]
            .into_iter()
            .flat_map(|o| ways().map(|w| (o, w)))
        {
            let name = format!("{code:?}, over the old one {over}, {way:?}");
            let mut screen = closed();
            let screen = &mut screen;
            key(screen, Code::All, false, 1_000);
            key(screen, code, ctrl, 2_000);
            assert_eq!(copied(screen), [REQUEST], "{name}");
            if draft(screen) == REQUEST {
                key(screen, Code::All, false, 3_000);
                if !over {
                    key(screen, Code::Backspace, false, 4_000);
                    assert_eq!(draft(screen), "", "{name}");
                }
            }
            screen.input(way, 5_000);
            assert_eq!(draft(screen), REQUEST, "{name}");
            assert_eq!(marks(screen), was, "{name}");
        }
    }
    // Ctrl+U leaves the clipboard alone, so the same words come from elsewhere. Ctrl+Y knows them.
    for way in ways() {
        let mut screen = closed();
        let screen = &mut screen;
        key(screen, Code::Char('u'), true, 1_000);
        assert_eq!((draft(screen), copied(screen).len()), ("".into(), 0));
        let same = matches!(way, Input::Key(_));
        screen.input(way, 2_000);
        assert_eq!(draft(screen), REQUEST);
        assert_eq!(marks(screen) == was, same, "{}", marks(screen));
    }
    // A paste also ends the question about a new default.
    let mut screen = closed_in(sample::connections());
    let screen = &mut screen;
    for (code, ctrl, ms) in [
        (Code::All, false, 1_000),
        (Code::Copy, false, 2_000),
        (Code::Backspace, false, 3_000),
        (Code::Tab, false, 4_000),
        (Code::Down, false, 5_000),
        (Code::Char('s'), true, 6_000),
    ] {
        key(screen, code, ctrl, ms);
    }
    assert_eq!(draft(screen), "");
    assert!(text(screen).contains("Save default"), "{}", text(screen));
    screen.input(Input::Paste(REQUEST.into()), 7_000);
    assert!(!text(screen).contains("Save default"), "{}", text(screen));
    assert_eq!((draft(screen), marks(screen)), (REQUEST.into(), was));
}

// [screen.restart] [screen.select]
#[test]
fn a_new_vapor_waits_for_a_selection_and_for_what_was_cut() {
    let mut screen = opened(sample::quiet(), true, 80, 30);
    let screen = &mut screen;
    screen.input(Input::Paste("fix the upload".into()), 1_000);
    for (ms, code, due) in [
        (2_000, Code::All, 62_000),
        (3_000, Code::Esc, 0),
        (4_000, Code::All, 64_000),
        (5_000, Code::Cut, 65_000),
        (6_000, Code::Char('x'), 0),
    ] {
        key(screen, code, false, ms);
        screen.frame();
        assert_eq!(screen.restart_at(), due, "{code:?}");
    }
}

/// F2 with this voice in the prompt, an answer, or a reply.
fn speaking(part: Which, voice: &Voice) -> Screen {
    if part == Which::Sessions {
        let mut screen = replies::pinned(true, 80);
        screen.reply_voice(voice.clone(), true);
        return screen;
    }
    let mut home = sample::busy();
    home.needs[0].reply = Reply::Text;
    let prompt = crate::prompt::Prompt::default().with_voice(voice.clone(), true);
    let mut parts = with_prompt(prompt);
    let queue = queue::Queue::default().with_voice(voice.clone(), true);
    parts[Which::Queue as usize] = Box::new(queue);
    parts[Which::Setup as usize] = Box::new(FirstRun::showing(computer(true)));
    let mut screen = Screen::new(parts, None, None);
    screen.clock(sample::NOW, 3_600);
    screen.resize(80, 40);
    screen.daemon(all(home), 0);
    if part == Which::Queue {
        press(&mut screen, Code::Down, 500);
    }
    screen
}

const LISTENS: &str = r#"{"is":"listening"}"#;
const OVER: &str = r#"{"is":"over"}"#;

// [screen.select] [prompt.voice]
#[test]
fn a_selection_stays_wherever_nobody_says_a_word() {
    for part in [Which::Prompt, Which::Queue, Which::Sessions] {
        for whole in [true, false] {
            let voice = Voice::pretend();
            let mut screen = speaking(part, &voice);
            let screen = &mut screen;
            screen.frame();
            screen.shown(600);
            screen.input(Input::Paste("fix foo bar".into()), 1_000);
            if whole {
                key(screen, Code::All, false, 2_000);
            } else {
                select(screen, "fix", 2_000);
            }
            press(screen, Code::F2, 3_000);
            voice.say(LISTENS);
            screen.learned(3_100);
            screen.frame();
            let mut sent = asked(press(screen, Code::Enter, 4_000));
            voice.say(OVER);
            screen.learned(4_300);
            screen.frame();
            sent.extend(asked(screen.effects()));
            let left = format!("{}\n{sent:?}", text(screen));
            assert!(left.contains("fix foo bar"), "{part:?}, {whole}\n{left}");
        }
    }
}

// A press closes the microphone, and the last words come while the button is still down.
// [screen.select] [prompt.voice]
#[test]
fn a_drag_goes_on_when_the_last_words_come() {
    let voice = Voice::pretend();
    let mut screen = speaking(Which::Prompt, &voice);
    let screen = &mut screen;
    screen.input(Input::Paste("one two three four".into()), 1_000);
    press(screen, Code::F2, 2_000);
    voice.say(LISTENS);
    screen.learned(2_100);
    let (from, _) = found(screen, "two three");
    down(screen, from, 3_000);
    let (_, to) = found(screen, "two");
    drag(screen, to, 3_200);
    assert_eq!(marked(screen), "two");
    voice.say(r#"{"is":"words","text":"and more"}"#);
    voice.say(OVER);
    screen.learned(3_400);
    let (_, to) = found(screen, "two three");
    drag(screen, to, 3_600);
    up(screen, to, 3_700);
    assert_eq!(marked(screen), "two three");
    assert_eq!(draft(screen), "one two three four and more");
}

pub(super) const NONE: [&str; 0] = [];

// [screen.tap]
/// Another question can take its place, and its answer must not end up there.
#[test]
fn an_input_that_has_just_moved_takes_no_click() {
    let mut home = sample::quiet();
    let mut questions = sample::busy().needs.into_iter();
    let question = questions.find(|n| n.reply == Reply::Text).unwrap();
    home.needs = vec![question.clone()];
    let screen = &mut opened(home.clone(), true, 80, 40);
    press(screen, Code::Down, 1_000);
    for (ms, input) in [
        (1_100, pressed('x')),
        (1_200, back()),
        (1_300, Input::Paste("fix the upload".into())),
    ] {
        screen.input(input, ms);
    }
    let (before, _) = cells(screen, "the upload");
    home.version += 1;
    let id = "new".into();
    home.needs.insert(0, Need { id, ..question });
    screen.daemon(all(home), 10_000);
    let mut click_and_type = |ms: u64, letter: char| {
        let (at, _) = cells(screen, "the upload");
        screen.shown(ms);
        down(screen, at, ms + 100);
        up(screen, at, ms + 150);
        screen.input(pressed(letter), ms + 200);
        (at, text(screen))
    };
    let (at, shown) = click_and_type(10_010, 'n');
    assert!(at.1 > before.1, "{at:?} {before:?}\n{shown}");
    assert!(shown.contains("fix the uploadn"), "{shown}");
    // Once it has stood still, a click counts.
    let (_, shown) = click_and_type(11_000, 'o');
    assert!(shown.contains("fix othe uploadn"), "{shown}");
}

// [prompt.start] [screen.select]
#[test]
fn a_reason_takes_the_place_of_the_words_about_a_selection() {
    let mut home = sample::quiet();
    sample::name_models(&mut home);
    for model in &mut home.models[2].models {
        model.room = Room::UsedUp { until: None };
    }
    for (cols, rows) in [(80, 5), (80, 24), (80, 44), (180, 24)] {
        let mut screen = opened(home.clone(), true, cols, rows);
        let screen = &mut screen;
        screen.input(Input::Paste("@neon ".into()), 1_000);
        screen.input(Input::Paste("Fix it".into()), 1_100);
        let left = Key {
            shift: true,
            ..Key::plain(Code::Left)
        };
        screen.input(Input::Key(left), 2_000);
        press(screen, Code::Enter, 3_000);
        let shown = text(screen);
        assert_eq!(draft(screen), "Fix it", "{cols}x{rows}\n{shown}");
        assert!(
            shown.contains("No login has room"),
            "{cols}x{rows}\n{shown}"
        );
    }
}

// [prompt.names] [screen.select]
#[test]
fn the_question_about_a_name_is_in_view_at_every_size() {
    let draft_text = "/model sonet Fix it";
    for (cols, rows) in [30, 40, 80, 120, 180]
        .into_iter()
        .flat_map(|cols| [3, 5, 6, 12, 18, 24, 30, 36, 42].map(|rows| (cols, rows)))
    {
        for (home, letters) in [
            (sample::quiet(), 0),
            (sample::quiet(), 4),
            (sample::busy(), 0),
            (sample::busy(), 4),
        ] {
            let mut screen = opened(home, true, cols, rows);
            let screen = &mut screen;
            screen.input(Input::Paste(draft_text.into()), 1_000);
            for n in 0..letters {
                let left = Key {
                    shift: true,
                    ..Key::plain(Code::Left)
                };
                screen.input(Input::Key(left), 2_000 + n);
            }
            press(screen, Code::Enter, 3_000);
            let shown = text(screen);
            let at = format!("{cols}x{rows}, {letters} letters selected\n{shown}");
            assert_eq!(draft(screen), draft_text, "{at}");
            assert!(shown.contains("doesn't know sonet"), "{at}");
            // From six rows on, a short question stands in the last one, and the lists keep theirs.
            if cols == 80 && (6..38).contains(&rows) {
                let last = shown.lines().last().unwrap_or_default();
                assert!(last.contains("doesn't know sonet"), "{at}");
            }
        }
    }
}
