// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [screen.select] [screen.tap] What somebody clicks or selects while the screen changes: rows
//! come above, an age beside a title goes up, or a new frame is on its way to the terminal.

use super::*;
use vapor_proto::home::{Live, Moment, Now, Recent};

/// Large windows, and the sizes where the columns change.
const WINDOWS: [(u16, u16); 10] = [
    (80, 48),
    (99, 82),
    (104, 39),
    (156, 82),
    (164, 48),
    (218, 50),
    (219, 50),
    (240, 43),
    (315, 87),
    (360, 93),
];

pub(super) fn moment(kind: MomentKind, text: &str) -> Moment {
    let mut moment = sample::busy().recent.remove(0).moments.remove(0);
    (moment.kind, moment.text, moment.at) = (kind, text.into(), sample::NOW);
    (moment.open, moment.lines) = (false, Vec::new());
    moment
}

/// The daemon says what this session did last. Nothing is drawn yet.
pub(super) fn hears(screen: &mut Screen, id: &str, seq: u64, moments: Vec<Moment>, ms: u64) {
    let recent = Recent {
        session: id.into(),
        seq,
        more: false,
        moments,
    };
    let change = HomeChange {
        version: screen.home.version + 1 + screen.held.len() as u64,
        recent: vec![recent],
        ..HomeChange::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(change))), ms);
}

/// The answers that the screen sends, with the request that each is for.
fn answers(screen: &mut Screen) -> Vec<(String, String)> {
    let effects = screen.effects().into_iter();
    let asked = effects.filter_map(|effect| match effect {
        Effect::Ask(_, HomeRequest::Answer { need, given, .. }) => {
            Some((need, format!("{given:?}")))
        }
        _ => None,
    });
    asked.collect()
}

fn said(text: &str) -> Vec<Moment> {
    vec![moment(MomentKind::Said, text)]
}

// ---- A press while the terminal still takes a new frame ----

#[test]
fn a_drag_from_a_press_during_a_write_takes_the_words_that_came() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    hears(screen, "s0", 1_000, said("Short"), 1_000);
    let (_, (col, row)) = cells(screen, Region::Main, "Short");
    screen.shown(4_000);
    let longer = "Short no more, but a long line.";
    hears(screen, "s0", 1_001, said(longer), 5_000);
    screen.prepare();
    // The write takes 30 ms, and the press comes meanwhile.
    screen.shown(5_030);
    screen.input_at(Input::Press { col, row }, 5_031, 5_020);
    screen.input_at(Input::Drag { col: col + 20, row }, 5_300, 5_300);
    screen.input_at(Input::Release { col: col + 20, row }, 5_400, 5_400);
    assert_eq!(copied(screen), ["t no more, but a long"]);
}

#[test]
fn a_drag_from_a_press_during_a_write_never_splits_a_letter() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    hears(screen, "s0", 1_000, said("鍵を回す鍵を回す"), 1_000);
    let ((col, row), _) = cells(screen, Region::Main, "鍵を回す");
    screen.shown(4_000);
    hears(screen, "s0", 1_001, said("Turn the key now"), 5_000);
    screen.prepare();
    screen.shown(5_030);
    screen.input_at(Input::Press { col, row }, 5_031, 5_020);
    screen.input_at(Input::Drag { col: col + 7, row }, 5_300, 5_300);
    screen.input_at(Input::Release { col: col + 7, row }, 5_400, 5_400);
    // The words that the person saw are gone, so nothing is fine, too.
    let words = copied(screen);
    assert!(words.is_empty() || words == ["Turn the"], "{words:?}");
}

#[test]
fn a_drag_from_a_press_during_a_write_finds_its_row() {
    let mut screen = pinned(false, 80);
    let screen = &mut screen;
    let lines = "alpha one\nbravo two\ncharlie three\ndelta four\necho five";
    hears(screen, "s0", 1_000, said(lines), 1_000);
    let ((col, row), _) = cells(screen, Region::Main, "charlie");
    screen.shown(4_000);
    let mut next = said(lines);
    next.push(moment(MomentKind::Update, "Two of them wait"));
    hears(screen, "s0", 1_001, next, 5_000);
    screen.prepare();
    screen.shown(5_030);
    screen.input_at(Input::Press { col, row }, 5_031, 5_020);
    let (_, to) = cells(screen, Region::Main, "delta four");
    screen.input_at(
        Input::Drag {
            col: to.0,
            row: to.1,
        },
        5_300,
        5_300,
    );
    screen.input_at(
        Input::Release {
            col: to.0,
            row: to.1,
        },
        5_400,
        5_400,
    );
    assert_eq!(copied(screen), ["charlie three\ndelta four"]);
}

// ---- Two quick clicks ----

/// Cells over the words of each row that a click opens, not only the first cell of it.
fn on_words(screen: &mut Screen) -> Vec<Cell> {
    let frame = screen.frame();
    let mut all = Vec::new();
    for row in &frame.rows {
        for spot in &row.spots {
            let is_text = matches!(&spot.what, What::Words(text, _) if text.as_str().width() > 3);
            if spot.tap.is_none() && row.tap.is_some() && is_text {
                all.push((spot.x + spot.width / 2, row.y));
            }
        }
    }
    all.retain(|(x, y)| targets::hit(frame, *x, *y).is_some());
    all
}

/// Two clicks, 180 ms apart, and the terminal shows a frame after each step.
fn double_click(screen: &mut Screen, at: Cell, ms: u64) {
    for ms in [ms, ms + 180] {
        down(screen, at, ms);
        screen.frame();
        up(screen, at, ms + 80);
        screen.frame();
    }
}

/// Every session has an answer that fills its page, as most real ones do.
#[test]
fn two_clicks_on_a_row_copy_nothing() {
    let (mut wrong, mut rows, mut summary) = (Vec::new(), 0, Vec::new());
    let answer = "The script keeps the old name and the new one side by side. ".repeat(120);
    let made = |cols, high| {
        let mut screen = opened(sample::busy(), true, cols, high);
        for (n, session) in sample::busy().sessions.iter().enumerate() {
            hears(
                &mut screen,
                &session.id,
                1_000,
                said(&answer),
                1_000 + n as u64,
            );
        }
        screen.settle(5_000);
        screen.frame();
        screen
    };
    for (cols, high) in [(99, 82), (104, 39), (156, 82), (360, 93)] {
        let all: Vec<_> = on_words(&mut made(cols, high))
            .into_iter()
            .filter(|(col, _)| cols < 92 || *col > 54)
            .collect();
        let (mut here, mut bad) = (0, 0);
        // Some places from all over the grids. Each gets a screen of its own.
        for at in all.iter().step_by(all.len().div_ceil(6)) {
            let mut screen = made(cols, high);
            let screen = &mut screen;
            double_click(screen, *at, 10_000);
            here += 1;
            let words = copied(screen);
            if !words.is_empty() {
                bad += 1;
                let open = screen.reading_session().map(str::to_owned);
                wrong.push(format!(
                    "{cols}x{high} at {at:?}, {open:?} is open: {words:?}"
                ));
            }
        }
        rows += here;
        summary.push(format!("{cols}x{high}: {bad} of {here}"));
    }
    let n = wrong.len();
    let summary = summary.join(", ");
    assert!(
        n == 0,
        "{n} of {rows} places ({summary})\n{}",
        wrong.join("\n")
    );
}

#[test]
fn two_clicks_on_a_row_leave_what_was_cut() {
    let mut screen = opened(sample::busy(), true, 156, 82);
    let screen = &mut screen;
    screen.input(Input::Paste("The only copy".into()), 1_000);
    key(screen, Code::All, false, 2_000);
    key(screen, Code::Char('x'), true, 3_000);
    assert_eq!(copied(screen), ["The only copy"]);
    let (at, _) = cells(screen, Region::Tiles, "Rotate the signing keys");
    double_click(screen, at, 10_000);
    assert_eq!(screen.reading_session(), Some("s1"));
    // The reply has the cursor now.
    key(screen, Code::Char('y'), true, 21_000);
    let shown = text(screen);
    assert!(shown.contains("The only copy"), "{shown}");
}

#[test]
fn a_click_after_a_drag_takes_no_word() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let (from, to) = cells(screen, Region::Main, "holds the lock");
    down(screen, from, 10_000);
    drag(screen, to, 10_100);
    up(screen, to, 10_150);
    assert_eq!(copied(screen), ["holds the lock"]);
    // A single click ends the highlight, however soon it comes.
    click(screen, from, 10_300);
    assert_eq!((copied(screen), lit(screen)), (Vec::new(), String::new()));
}

// ---- Approvals ----

#[test]
fn after_a_slow_paste_an_answer_waits_for_the_button_too() {
    for cols in [80, 164, 240] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        let screen = &mut screen;
        screen.input(Input::PasteStopped("A slow draft".into()), 10_000);
        screen.input(Input::PasteEnd, 10_500);
        let (at, _) = cells(screen, Region::Main, "Allow once");
        answers(screen);
        down(screen, at, 12_000);
        assert_eq!(answers(screen), [], "{cols}: the button is still down");
    }
}

#[test]
fn holding_the_button_does_not_count_as_reading() {
    let mut seen = 0;
    for (cols, high) in [(219, 50), (240, 43), (315, 87), (360, 93)] {
        let mut home = sample::busy();
        let long: Vec<_> = (0..12).map(|n| format!("./step-{n} --now")).collect();
        home.needs[0].text = long.join("\n");
        let mut screen = opened(home, true, cols, high);
        let screen = &mut screen;
        let (at, _) = cells(screen, Region::Main, "Allow once");
        screen.shown(0);
        answers(screen);
        let (col, row) = at;
        screen.input(Input::Point { col, row }, 10_000);
        screen.frame();
        screen.shown(10_000);
        let more = screen.frame().rows.iter().any(|r| r.more);
        seen += usize::from(more);
        down(screen, at, 10_100);
        up(screen, at, 10_450);
        let given = answers(screen);
        assert_eq!(given, [], "{cols}x{high}, more: {more}\n{}", text(screen));
    }
    assert!(
        seen > 0,
        "no request here has words that only the preview shows"
    );
}

// ---- What ends a highlight ----

/// One minute passes, so the ages beside the titles change.
fn a_minute(screen: &mut Screen, ms: u64) {
    screen.clock(sample::NOW + 61, 3_600);
    screen.settle(ms);
    screen.frame();
}

#[test]
fn a_highlight_outlives_the_age_beside_it() {
    let mut wrong = Vec::new();
    for (name, mut screen, region, words) in places() {
        let screen = &mut screen;
        let words = cells(screen, region, words);
        select(screen, words, 20_000);
        assert_eq!(copied(screen).len(), 1);
        let before = (lit(screen), text(screen));
        a_minute(screen, 22_000);
        if lit(screen) != before.0 {
            wrong.push(format!("{name} at {}", screen.cols));
        }
    }
    assert!(wrong.is_empty(), "the highlight went away in: {wrong:#?}");
}

// [screen.select]
/// A drag over several rows takes their ages, too, and one of them goes up on the way.
#[test]
fn a_drag_over_rows_outlives_their_ages() {
    let mut tried = 0;
    for (cols, high) in [(80, 48), (156, 82), (315, 87)] {
        let start = || {
            let mut screen = opened(sample::busy(), true, cols, high);
            pass(&mut screen, 9_000);
            screen
        };
        let minutes = |spot: &crate::layout::Spot| {
            let What::Words(text, _) = &spot.what else {
                return false;
            };
            let age = text.as_str().trim().strip_suffix('m');
            age.is_some_and(|age| age.parse::<u32>().is_ok())
        };
        // The drag starts inside the title, so the row is selected in part.
        let aged = |row: &Row| {
            let title = row.spots.iter().find(|spot| spot.width > 8)?;
            let has = row.spots.iter().any(minutes);
            has.then_some((title.x + 3, row.y))
        };
        let rows: Vec<Cell> = start().frame().rows.iter().filter_map(aged).collect();
        for from in rows {
            let end = (from.0 + 6, from.1 + 1);
            let screen = &mut start();
            down(screen, from, 10_000);
            drag(screen, end, 10_300);
            assert!(screen.selection.reads(), "{cols}: {from:?}");
            let old = text(screen);
            a_minute(screen, 10_500);
            assert_ne!(text(screen), old);
            assert!(screen.selection.reads(), "{cols}: {from:?}");
            tried += 1;
        }
    }
    assert!(tried > 6, "{tried}");
}

#[test]
fn ctrl_c_after_a_minute_does_not_clear_the_draft() {
    for cols in [80, 164, 240] {
        let mut screen = opened(sample::busy(), true, cols, 48);
        let screen = &mut screen;
        screen.input(Input::Paste("Draft".into()), 1_000);
        let words = cells(screen, Region::Tiles, "upload test");
        select(screen, words, 20_000);
        copied(screen);
        a_minute(screen, 22_000);
        let shown = text(screen);
        key(screen, Code::Char('c'), true, 23_000);
        assert_eq!(draft(screen), "Draft", "{cols}\n{shown}");
    }
}

#[test]
fn a_highlight_outlives_an_update_above_it() {
    for cols in [80, 99, 164, 240] {
        let mut screen = pinned(false, cols);
        let screen = &mut screen;
        let region = Columns::of(cols)
            .side
            .map_or(Region::Main, |_| Region::Side);
        let words = cells(screen, region, "holds the lock");
        select(screen, words, 10_000);
        assert_eq!(lit(screen), "holds the lock");
        let recent = screen.home.recent("s0").unwrap();
        let (seq, mut moments) = (recent.seq + 1, recent.moments.clone());
        moments.push(moment(MomentKind::Update, "The tests run now"));
        hears(screen, "s0", seq, moments, 12_000);
        screen.settle(12_500);
        let shown = text(screen);
        assert!(shown.contains("holds the lock"), "{cols}\n{shown}");
        assert_eq!(lit(screen), "holds the lock", "{cols}\n{shown}");
    }
}

#[test]
fn ctrl_c_after_the_preview_changed_does_not_clear_the_draft() {
    let mut screen = opened(sample::busy(), true, 240, 43);
    let screen = &mut screen;
    screen.input(Input::Paste("Draft".into()), 1_000);
    let ((col, row), _) = cells(screen, Region::Tiles, "upload test");
    screen.input(Input::Point { col, row }, 2_000);
    let words = cells(screen, Region::Side, "holds the lock");
    select(screen, words, 10_000);
    assert_eq!(copied(screen), ["holds the lock"]);
    // On its way back, the pointer passes another session.
    let other = screen
        .frame()
        .rows
        .iter()
        .find(|r| r.region == Region::Tiles && r.key == "s2")
        .map(|r| (r.margins.left + 3, r.y))
        .unwrap();
    screen.input(
        Input::Point {
            col: other.0,
            row: other.1,
        },
        11_000,
    );
    let shown = text(screen);
    key(screen, Code::Char('c'), true, 12_000);
    assert_eq!(draft(screen), "Draft", "{shown}");
}

// ---- What moves while the button is down ----

/// The daemon says what goes on in this session. Nothing is drawn yet.
fn does(screen: &mut Screen, id: &str, words: &str, ms: u64) {
    let live = vec![Live::Doing(words.into())];
    let change = HomeChange {
        version: screen.home.version + 1 + screen.held.len() as u64,
        live: vec![Now {
            id: id.into(),
            live,
        }],
        ..HomeChange::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(change))), ms);
}

#[test]
fn no_words_of_the_list_change_while_the_button_is_down() {
    let mut wrong = Vec::new();
    for (cols, high) in WINDOWS {
        let mut screen = opened(sample::busy(), true, cols, high);
        let screen = &mut screen;
        does(screen, "s0", "Reading one.rs", 9_000);
        screen.settle(9_500);
        screen.frame();
        // The words of the list change four times a second at most, so these wait a moment.
        does(screen, "s0", "Reading two.rs", 9_510);
        screen.settle(9_600);
        screen.frame();
        does(screen, "s0", "Reading three.rs", 9_700);
        let title = screen
            .frame()
            .rows
            .iter()
            .find(|r| r.key == "s0" && r.region == Region::Tiles);
        let Some(at) = title.map(|r| (r.margins.left + 3, r.y)) else {
            continue;
        };
        let before = text(screen);
        down(screen, at, 9_720);
        screen.settle(10_000);
        let after = text(screen);
        if after != before {
            let lines = before.lines().zip(after.lines()).filter(|(a, b)| a != b);
            let lines: Vec<_> = lines
                .map(|(a, b)| format!("{}\n  {}", a.trim(), b.trim()))
                .collect();
            wrong.push(format!("{cols}x{high}\n  {}", lines.join("\n  ")));
        }
    }
    assert!(wrong.is_empty(), "words changed at\n{}", wrong.join("\n"));
}

/// The preview beside the list shows a session that goes on while somebody selects there.
#[test]
fn a_preview_keeps_its_rows_while_the_button_is_down() {
    let mut wrong = Vec::new();
    for (cols, high) in [(240, 43), (315, 87), (360, 93)] {
        let mut screen = opened(sample::busy(), true, cols, high);
        let screen = &mut screen;
        let ((col, row), _) = cells(screen, Region::Tiles, "upload test");
        screen.input(Input::Point { col, row }, 2_000);
        let old = screen.home.recent("s0").unwrap().moments.clone();
        let more = |n: usize| {
            let news = (0..n).map(|n| moment(MomentKind::Update, &format!("News {n}")));
            old.iter().cloned().chain(news).collect::<Vec<_>>()
        };
        hears(screen, "s0", 1_000, more(1), 9_000);
        screen.settle(9_500);
        screen.frame();
        hears(screen, "s0", 1_001, more(2), 9_510);
        screen.settle(9_600);
        screen.frame();
        hears(screen, "s0", 1_002, more(4), 9_700);
        screen.settle(9_700);
        let (from, to) = cells(screen, Region::Side, "holds the lock");
        let before = text(screen);
        down(screen, from, 9_720);
        screen.settle(10_000);
        screen.frame();
        drag(screen, to, 10_020);
        up(screen, to, 10_100);
        let words = copied(screen);
        if words != ["holds the lock"] {
            wrong.push(format!(
                "{cols}x{high}: {words:?}\n{before}\n{}",
                text(screen)
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Two clicks and three on a line whose first rows are above the edge.
#[test]
fn three_clicks_take_the_whole_line() {
    let words: Vec<_> = (0..90).map(|n| format!("word{n}")).collect();
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let above: Vec<_> = (0..6).map(|n| format!("Line {n}")).collect();
    let below: Vec<_> = (0..40).map(|n| format!("Row {n}")).collect();
    let all = [above.join("\n"), words.join(" "), below.join("\n")].join("\n");
    hears(screen, "s0", 1_000, said(&all), 1_000);
    for _ in 0..40 {
        if !text(screen).contains("word5 ") {
            break;
        }
        screen.input(
            Input::Wheel {
                by: 1,
                col: 20,
                row: 8,
            },
            2_000,
        );
    }
    let shown = text(screen);
    let first = (0..90)
        .find(|n| shown.contains(&format!("word{n} ")))
        .unwrap();
    assert!((6..60).contains(&first), "{shown}");
    let (at, _) = cells(screen, Region::Main, &format!("word{}", first + 3));
    for ms in [10_000, 10_150, 10_300] {
        click(screen, at, ms);
    }
    let last = copied(screen).pop().unwrap();
    assert_eq!(last, words.join(" "), "{shown}");
}

/// The end of a path in the last row in view goes on below it.
#[test]
fn two_clicks_take_a_path_that_goes_on_below_the_edge() {
    let path = format!("/var/log/{}upload.log", "a-long-folder/".repeat(14));
    let mut tried = 0;
    for above in 5..20 {
        let mut screen = pinned(true, 80);
        let screen = &mut screen;
        let lines: Vec<_> = (0..above).map(|n| format!("Row {n}")).collect();
        let below = "After it\n".repeat(30);
        let all = format!("{}\n{path}\n{below}", lines.join("\n"));
        hears(screen, "s0", 1_000, said(&all), 1_000);
        let shown = text(screen);
        if !shown.contains("/var/log") || shown.contains("upload.log") {
            continue;
        }
        tried += 1;
        let (at, _) = cells(screen, Region::Main, "/var/log");
        for ms in [10_000, 10_150] {
            click(screen, at, ms);
        }
        assert_eq!(copied(screen), [path.as_str()], "{above}\n{shown}");
    }
    assert!(tried > 0);
}

// ---- What a copy has ----

/// Each title that takes two rows, in the list, on the cards, and on the tiles.
#[test]
fn a_title_on_two_rows_is_one_line() {
    let (mut wrong, mut tried) = (Vec::new(), 0);
    for (cols, high) in WINDOWS.into_iter().chain([(40, 82), (60, 42)]) {
        let mut screen = opened(sample::busy(), true, cols, high);
        let screen = &mut screen;
        for (n, session) in sample::busy().sessions.iter().enumerate() {
            let Some((from, to)) = on_two_rows(screen, &session.title) else {
                continue;
            };
            tried += 1;
            select(screen, (from, to), 10_000 * (n as u64 + 1));
            let words = copied(screen);
            if words != [session.title.as_str()] {
                wrong.push(format!("{cols}x{high}: {words:?}"));
            }
        }
    }
    let n = wrong.len();
    assert!(n == 0, "{n} of {tried}\n{}", wrong.join("\n"));
}

/// The first and the last cell of a title that goes on in a second row.
fn on_two_rows(screen: &mut Screen, title: &str) -> Option<(Cell, Cell)> {
    let words: Vec<_> = title.split(' ').collect();
    let find = |row: &Row, part: &str| {
        row.spots.iter().find_map(|spot| match &spot.what {
            What::Words(text, _) if text.as_str().trim() == part => {
                let blank = text.as_str().len() - text.as_str().trim_start().len();
                Some(spot.x + blank as u16)
            }
            _ => None,
        })
    };
    let rows = &screen.frame().rows;
    (1..words.len()).find_map(|n| {
        let (first, second) = (words[..n].join(" "), words[n..].join(" "));
        rows.iter().find_map(|row| {
            let from = find(row, &first)?;
            let below = |next: &&Row| next.item() == row.item() && next.y == row.y + 1;
            let next = rows.iter().find(below)?;
            let to = find(next, &second)? + second.len() as u16 - 1;
            Some(((from, row.y), (to, next.y)))
        })
    })
}

/// A command that failed is the one that a person copies to run it again.
#[test]
fn a_failed_command_on_two_rows_is_copied_whole() {
    let command = "cargo test --locked -p vapor-home --lib screen::whole::reading -- --nocapture \
                   --test-threads 1 --include-ignored";
    let mut wrong = Vec::new();
    for (cols, high) in [(219, 50), (240, 43), (315, 87), (360, 93)] {
        let mut screen = opened(sample::busy(), true, cols, high);
        let screen = &mut screen;
        let ((col, row), _) = cells(screen, Region::Tiles, "upload test");
        screen.input(Input::Point { col, row }, 500);
        let mut failed = moment(MomentKind::Ran, command);
        failed.lines.push(vapor_proto::home::MomentLine {
            kind: vapor_proto::home::LineKind::Failed,
            text: "error: 1 target failed".into(),
        });
        let mut all = said("Now the tests.");
        all.push(failed);
        hears(screen, "s0", 1_000, all, 1_000);
        screen.settle(2_000);
        let shown = text(screen);
        let (from, _) = cells(screen, Region::Side, "cargo test --locked");
        let (_, to) = cells(screen, Region::Side, "--include-ignored");
        select(screen, (from, to), 10_000);
        let words = copied(screen);
        if words != [command] {
            wrong.push(format!("{cols}x{high}: {words:?}\n{shown}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Three clicks on a command of one row take the command, and not how it ended.
#[test]
fn three_clicks_on_a_failed_command_take_the_command() {
    let mut wrong = Vec::new();
    for (cols, high) in [(315, 87), (360, 93)] {
        let mut screen = opened(sample::busy(), true, cols, high);
        let screen = &mut screen;
        let ((col, row), _) = cells(screen, Region::Tiles, "upload test");
        screen.input(Input::Point { col, row }, 500);
        let mut failed = moment(MomentKind::Ran, "cargo test --locked");
        failed.lines.push(vapor_proto::home::MomentLine {
            kind: vapor_proto::home::LineKind::Failed,
            text: "error: 1 target failed".into(),
        });
        let mut all = said("Now the tests.");
        all.push(failed);
        hears(screen, "s0", 1_000, all, 1_000);
        screen.settle(2_000);
        let (at, _) = cells(screen, Region::Side, "cargo test --locked");
        for ms in [10_000, 10_150, 10_300] {
            click(screen, at, ms);
        }
        let words = copied(screen).pop();
        if words.as_deref() != Some("cargo test --locked") {
            wrong.push(format!("{cols}x{high}: {words:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---- Somebody who changes their mind ----

#[test]
fn a_drag_back_to_its_start_copies_nothing() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let (from, to) = cells(screen, Region::Main, "holds the lock");
    down(screen, from, 10_000);
    drag(screen, to, 10_200);
    drag(screen, from, 10_600);
    up(screen, from, 10_700);
    assert_eq!(copied(screen), NONE);
}

/// The button stays down for longer than the events of the daemon wait, and rows come above.
#[test]
fn a_drag_that_rests_keeps_its_words() {
    let mut wrong = Vec::new();
    for news in [
        "The tests run now",
        "The tests run now, and after them I'll write down what changed",
    ] {
        let mut screen = pinned(false, 80);
        let screen = &mut screen;
        let (from, to) = cells(screen, Region::Main, "holds the lock");
        down(screen, from, 10_000);
        drag(screen, to, 10_200);
        assert_eq!(lit(screen), "holds the lock");
        let recent = screen.home.recent("s0").unwrap();
        let (seq, mut moments) = (recent.seq + 1, recent.moments.clone());
        moments.push(moment(MomentKind::Update, news));
        hears(screen, "s0", seq, moments, 10_300);
        for ms in [10_300, 12_000, 14_000, 15_300, 16_000] {
            screen.settle(ms);
            screen.frame();
        }
        up(screen, to, 16_500);
        let words = copied(screen);
        if !words.is_empty() && words != ["holds the lock"] {
            wrong.push(format!("{words:?}\n{}", text(screen)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Two frames come between the press and the release: the one that moves the rows, which the
/// terminal takes while the button goes down, and one more.
#[test]
fn a_quick_click_finds_its_row_after_two_frames() {
    let mut screen = opened(sample::busy(), true, 80, 48);
    let screen = &mut screen;
    let (at, _) = cells(screen, Region::Tiles, "Port the search filters");
    screen.shown(1_000);
    let mut day = sample::busy();
    day.version = screen.home.version + 1;
    day.needs.clear();
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(day))), 5_000);
    screen.settle(5_000);
    screen.prepare();
    screen.shown(5_030);
    let (now, _) = cells(screen, Region::Tiles, "Port the search filters");
    assert_ne!(at, now);
    let (col, row) = at;
    screen.input_at(Input::Press { col, row }, 5_031, 5_020);
    screen.clock(sample::NOW + 61, 3_600);
    screen.settle(5_040);
    screen.prepare();
    screen.shown(5_045);
    screen.input_at(Input::Release { col, row }, 5_100, 5_100);
    let shown = text(screen);
    assert_eq!(screen.reading_session(), Some("s9"), "{shown}");
}

// ---- A release that never comes ----

#[test]
fn a_lost_release_offers_ctrl_c() {
    let mut screen = pinned(true, 80);
    let screen = &mut screen;
    let (from, to) = cells(screen, Region::Main, "holds the lock");
    down(screen, from, 10_000);
    drag(screen, to, 10_200);
    screen.settle(30_000);
    let shown = text(screen);
    assert!(shown.contains("letters selected"), "{shown}");
}

// ---- A highlight that went away by itself ----

/// The words of a step are selected, and then the session does something else.
fn gone() -> Screen {
    let mut screen = opened(sample::busy(), true, 164, 48);
    screen.input(Input::Paste("Draft".into()), 1_000);
    does(&mut screen, "s0", "Reading one.rs", 1_100);
    screen.settle(9_000);
    let words = cells(&mut screen, Region::Tiles, "Reading one.rs");
    select(&mut screen, words, 10_000);
    assert_eq!(copied(&mut screen), ["Reading one.rs"]);
    does(&mut screen, "s0", "Writing two.rs", 10_700);
    screen.settle(11_000);
    let shown = text(&mut screen);
    assert!(shown.contains("Writing two.rs"), "{shown}");
    assert_eq!(lit(&mut screen), "");
    screen
}

// [screen.select]
#[test]
fn a_key_that_was_on_its_way_is_still_about_the_highlight() {
    let screen = &mut gone();
    key(screen, Code::Char('c'), true, 11_500);
    assert_eq!(copied(screen), ["Reading one.rs"]);
    assert_eq!(draft(screen), "Draft");
    // The next one does what it always does.
    key(screen, Code::Char('c'), true, 12_000);
    assert_eq!((copied(screen).len(), draft(screen)), (0, "".into()));

    // After two seconds, or after another key, it is about the page again.
    let screen = &mut gone();
    key(screen, Code::Char('c'), true, 13_100);
    assert_eq!((copied(screen).len(), draft(screen)), (0, "".into()));
    let screen = &mut gone();
    key(screen, Code::Char('s'), false, 11_300);
    assert_eq!(draft(screen), "Drafts");
    key(screen, Code::Char('c'), true, 11_500);
    assert_eq!((copied(screen).len(), draft(screen)), (0, "".into()));

    // The hand that scrolls can go on for a moment.
    let screen = &mut gone();
    let (by, col, row) = (1, 3, 20);
    screen.input(Input::Wheel { by, col, row }, 11_300);
    pass(screen, 11_310);
    key(screen, Code::Char('c'), true, 11_500);
    assert_eq!(copied(screen), ["Reading one.rs"]);
    assert_eq!(draft(screen), "Draft");

    // After a click, it is about the page.
    let screen = &mut gone();
    let empty = nowhere(screen);
    click(screen, empty, 11_300);
    key(screen, Code::Char('c'), true, 11_500);
    assert_eq!((copied(screen).len(), draft(screen)), (0, "".into()));

    // In an open session, Esc is about the highlight first, and then it goes back.
    let screen = &mut pinned(false, 80);
    let words = cells(screen, Region::Main, "holds the lock");
    select(screen, words, 10_000);
    hears(screen, "s0", 1_000, said("Something else"), 10_700);
    screen.settle(11_000);
    assert_eq!(lit(screen), "");
    key(screen, Code::Esc, false, 11_500);
    assert_eq!(screen.reading_session(), Some("s0"));
    key(screen, Code::Esc, false, 12_000);
    assert_eq!(screen.reading_session(), None);
}

/// Where at least nine blank cells stand between the words of a row.
fn gaps(screen: &mut Screen) -> Vec<Cell> {
    let rows = &screen.frame().rows;
    let two = |row: &Row| {
        let gap = |two: &[crate::layout::Spot]| {
            let end = two[0].x + two[0].width;
            (two[1].x >= end + 9).then_some((end + 2, row.y))
        };
        row.spots.windows(2).filter_map(gap).collect::<Vec<_>>()
    };
    rows.iter().flat_map(two).collect()
}

// [screen.select]
/// Each selected row keeps its own words, not only the last one.
#[test]
fn a_highlight_goes_when_a_row_in_it_loses_words() {
    let screen = &mut pinned(false, 80);
    hears(
        screen,
        "s0",
        1_000,
        said("- Alpha beta\n- Gamma delta"),
        1_000,
    );
    screen.settle(9_000);
    let (from, _) = cells(screen, Region::Main, "Alpha beta");
    let (_, to) = cells(screen, Region::Main, "Gamma delta");
    select(screen, (from, to), 10_000);
    assert_eq!(copied(screen), ["Alpha beta\n- Gamma delta"]);
    hears(screen, "s0", 1_001, said("- Alpha\n- Gamma delta"), 12_000);
    pass(screen, 13_000);
    let shown = text(screen);
    assert!(!shown.contains("Alpha beta"), "{shown}");
    assert!(!screen.selection.reads(), "{:?}", lit(screen));
}

// [screen.select]
/// The highlight before it goes away while the button is down for one that takes no letters.
#[test]
fn a_drag_back_to_its_start_copies_no_older_words() {
    let screen = &mut pinned(false, 80);
    hears(screen, "s0", 1_000, said("One old line\n\nAnd more"), 1_000);
    screen.settle(9_000);
    let older = cells(screen, Region::Main, "old line");
    select(screen, older, 10_000);
    assert_eq!(copied(screen), ["old line"]);
    let (from, _) = cells(screen, Region::Main, "more");
    down(screen, from, 12_000);
    hears(
        screen,
        "s0",
        1_001,
        said("One new line\n\nAnd more"),
        12_100,
    );
    pass(screen, 18_000);
    let shown = text(screen);
    assert!(shown.contains("new line"), "{shown}");
    let (from, to) = cells(screen, Region::Main, "more");
    drag(screen, to, 18_100);
    drag(screen, from, 18_200);
    up(screen, from, 18_300);
    assert_eq!(copied(screen), [""; 0]);
}

/// Every session goes away, and so do their rows.
fn all_go(screen: &mut Screen, ms: u64) {
    let change = HomeChange {
        version: screen.home.version + 1,
        needs: Some(Vec::new()),
        gone: screen.home.sessions.iter().map(|s| s.id.clone()).collect(),
        ..HomeChange::default()
    };
    screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(change))), ms);
}

// [screen.select]
/// Only blank cells are selected, and their row goes away while the button is down.
#[test]
fn blank_cells_that_go_away_leave_the_clipboard_alone() {
    let start = || {
        let mut screen = opened(sample::busy(), true, 164, 48);
        pass(&mut screen, 9_000);
        screen
    };
    let mut gone = 0;
    for from in gaps(&mut start()) {
        let screen = &mut start();
        let to = (from.0 + 5, from.1);
        down(screen, from, 10_000);
        drag(screen, to, 10_300);
        let read = screen.selection.reads();
        all_go(screen, 10_500);
        pass(screen, 16_000);
        gone += usize::from(read && !screen.selection.reads());
        up(screen, to, 17_000);
        assert_eq!(copied(screen), [""; 0], "{from:?}");
    }
    assert!(gone > 3, "{gone}");
}

// [screen.fast]
/// The pointer rests below a list, so its next rows come by themselves. Then the age that the
/// highlight begins on changes. The highlight goes away, and nothing is left to do until the
/// button goes up.
#[test]
fn the_screen_rests_while_the_button_stays_down() {
    let start = || {
        let mut screen = opened(sample::busy(), true, 80, 48);
        key(&mut screen, Code::Char('f'), true, 1_000);
        screen.resize(80, 18);
        pass(&mut screen, 9_000);
        screen
    };
    let mut gone = 0;
    for from in on_words(&mut start()).into_iter().filter(|(x, _)| *x > 60) {
        let screen = &mut start();
        down(screen, from, 10_000);
        drag(screen, (from.0, 17), 10_300);
        let mut wakes = 0;
        while let Some(due) = screen.selection.wake_at() {
            if wakes == 1 {
                screen.clock(sample::NOW + 200_000, 3_600);
            }
            pass(screen, due);
            wakes += 1;
            assert!(wakes < 100, "{from:?}: {:?}", screen.selection.wake_at());
        }
        gone += usize::from(wakes > 1 && !screen.selection.reads());
    }
    assert!(gone > 1, "{gone}");
}

// [screen.select]
#[test]
fn nobody_misses_a_highlight_without_letters() {
    let screen = &mut opened(sample::busy(), true, 164, 48);
    screen.input(Input::Paste("Draft".into()), 1_000);
    does(screen, "s0", "Reading one.rs", 1_100);
    screen.settle(9_000);
    let (from, to) = cells(screen, Region::Tiles, "Reading one.rs");
    down(screen, from, 10_000);
    drag(screen, to, 10_200);
    drag(screen, from, 10_400);
    assert_eq!(lit(screen), "");
    // The button stays down until the page goes on without it.
    does(screen, "s0", "Writing two.rs", 10_500);
    screen.settle(16_000);
    let shown = text(screen);
    assert!(shown.contains("Writing two.rs"), "{shown}");
    key(screen, Code::Char('c'), true, 16_500);
    assert_eq!((copied(screen).len(), draft(screen)), (0, "".into()));
}

// [screen.select]
#[test]
fn quick_clicks_around_a_stopped_paste_take_no_word() {
    for (region, word) in [(Region::Main, "beta"), (Region::Side, "public")] {
        let screen = &mut opened(sample::busy(), true, 240, 43);
        screen.input(Input::Paste("alpha beta".into()), 1_000);
        let (at, _) = cells(screen, region, word);
        click(screen, at, 10_000);
        // What is still to come would take the place of a word in the draft.
        screen.input(Input::PasteStopped(" gamma".into()), 10_150);
        click(screen, at, 10_250);
        assert_eq!((lit(screen), copied(screen).len()), ("".into(), 0));
    }
}

// [screen.select]
#[test]
fn a_new_size_leaves_the_words_to_the_key_that_comes_next() {
    let mut screen = opened(sample::busy(), true, 80, 48);
    let screen = &mut screen;
    screen.input(Input::Paste("Draft".into()), 1_000);
    let words = cells(screen, Region::Tiles, TITLE);
    select(screen, words, 10_000);
    assert_eq!(copied(screen), [TITLE]);
    screen.resize(79, 48);
    assert_eq!(lit(screen), "");
    key(screen, Code::Char('c'), true, 11_000);
    assert_eq!(copied(screen), [TITLE]);
    assert_eq!(draft(screen), "Draft");
    key(screen, Code::Char('c'), true, 12_000);
    assert_eq!(copied(screen), NONE);
    assert_eq!(draft(screen), "");

    // Whoever drags the edge of the window later changes its size more than once.
    screen.input(Input::Paste("Draft".into()), 13_000);
    let words = cells(screen, Region::Tiles, TITLE);
    select(screen, words, 14_000);
    assert_eq!(copied(screen), [TITLE]);
    pass(screen, 14_300);
    for (cols, ms) in [(80, 60_000), (79, 60_050)] {
        screen.resize(cols, 48);
        pass(screen, ms);
    }
    key(screen, Code::Char('c'), true, 61_000);
    assert_eq!(copied(screen), [TITLE]);
    assert_eq!(draft(screen), "Draft");
}

// [screen.select] [screen.tap]
#[test]
fn quick_clicks_that_close_a_page_take_no_word_behind_it() {
    for (region, words) in [(Region::Tiles, TITLE), (Region::Main, "Up next")] {
        for clicks in [2, 3] {
            let mut screen = opened(sample::busy(), true, 80, 48);
            let screen = &mut screen;
            let (at, _) = cells(screen, region, words);
            press(screen, Code::Char('?'), 1_000);
            pass(screen, 5_000);
            assert!(screen.help.is_some());
            for n in 0..clicks {
                click(screen, at, 10_000 + n * 160);
                pass(screen, 10_090 + n * 160);
            }
            assert!(screen.help.is_none());
            assert_eq!(copied(screen), NONE, "{clicks} on {words:?}");
        }
    }
}

// [screen.tap]
/// A new second brings a frame, and the terminal takes 40 ms for it. Meanwhile the button goes up
/// or down.
#[test]
fn a_click_in_a_session_counts_while_a_frame_is_on_its_way() {
    for cols in [80, 240] {
        for (down_at, up_at) in [(19_900, 20_010), (20_010, 20_090)] {
            let mut screen = pinned(false, cols);
            let screen = &mut screen;
            screen.clock(sample::NOW + 19, 3_600);
            pass(screen, 19_000);
            let ((col, row), _) = cells(screen, conversation(cols), "History");
            let before = text(screen);
            let button = [
                (down_at, Input::Press { col, row }),
                (up_at, Input::Release { col, row }),
            ];
            let mut button = button.into_iter().peekable();
            while let Some((at, input)) = button.next_if(|(at, _)| *at < 20_000) {
                screen.input_at(input, at, at);
                pass(screen, at);
            }
            screen.clock(sample::NOW + 20, 3_600);
            screen.settle(20_000);
            screen.prepare();
            screen.shown(20_040);
            for (at, input) in button {
                screen.input_at(input, at.max(20_040), at);
            }
            assert_ne!(text(screen), before, "{cols}, up at {up_at}");
        }
    }
}

// [screen.select]
/// The page waits five seconds for a button that is down. Then new rows push the selected words
/// out of view.
#[test]
fn words_that_leave_the_view_are_copied() {
    let screen = &mut pinned(true, 80);
    screen.input(Input::Paste("Draft".into()), 1_000);
    let (tab, _) = cells(screen, Region::Main, "History");
    click(screen, tab, 2_000);
    let steps: Vec<_> = (1..=60).map(|n| format!("Step {n} of it")).collect();
    let mut all = said(&steps.join("\n"));
    hears(screen, "s0", 2_001, all.clone(), 3_000);
    let (by, col, row) = (99, 3, 8);
    screen.input(Input::Wheel { by, col, row }, 4_000);
    pass(screen, 4_010);
    let shown = text(screen);
    let words = steps.iter().rfind(|step| shown.contains(step.as_str()));
    let words = words.unwrap_or_else(|| panic!("{shown}"));
    let (from, to) = cells(screen, Region::Main, words);
    down(screen, from, 10_000);
    drag(screen, to, 10_300);
    all.extend((1..=3).map(|n| moment(MomentKind::Said, &format!("And {n} more"))));
    hears(screen, "s0", 2_002, all, 10_500);
    pass(screen, 16_000);
    let shown = text(screen);
    assert!(!shown.contains(words), "{shown}");
    up(screen, to, 17_000);
    assert_eq!(copied(screen), [words.as_str()]);
    assert!(text(screen).contains("Draft"));
}

// [screen.select]
/// A drag beyond its edge brings the next rows no faster than it shows them.
#[test]
fn a_drag_out_of_a_low_pane_copies_every_row() {
    let lines: Vec<_> = (1..=40).map(|n| format!("line {n}")).collect();
    for (rows, by) in [(6, 25), (7, 25), (6, 5), (7, 5)] {
        let screen = &mut pinned(false, 80);
        hears(screen, "s0", 1_000, said(&lines.join("\n")), 1_000);
        screen.resize(80, rows);
        pass(screen, 1_100);
        let (col, row) = (3, 3);
        for (ms, by) in [(2_000, -99), (3_000, by)] {
            screen.input(Input::Wheel { by, col, row }, ms);
            pass(screen, ms + 100);
        }
        let shown = text(screen);
        let last = lines.iter().rposition(|line| shown.contains(line.as_str()));
        let last = last.unwrap_or_else(|| panic!("{rows}, {by}\n{shown}"));
        let (from, to) = cells(screen, Region::Main, &lines[last]);
        let upward = by == 25;
        let (start, end) = if upward {
            (to, (from.0, 0))
        } else {
            (from, (to.0 + 3, rows - 1))
        };
        down(screen, start, 10_000);
        for n in 0..6 {
            drag(screen, end, 10_200 + n * 100);
            pass(screen, 10_200 + n * 100);
        }
        up(screen, end, 10_800);
        let copies = copied(screen);
        let copy = copies.first().map_or("", String::as_str);
        let count = copy.lines().count();
        assert!(count > 6, "{rows}, {by}: {copies:?}");
        let first = if upward { last + 1 - count } else { last };
        assert_eq!(copy, lines[first..first + count].join("\n"), "{rows}, {by}");
    }
}

/// Blank rows at either end of a highlight don't count, and blank rows alone are nothing.
#[test]
fn blank_cells_leave_the_clipboard_alone() {
    let screen = &mut pinned(false, 80);
    hears(screen, "s0", 1_000, said("One\n\nTwo"), 1_000);
    screen.settle(2_000);
    let ((col, row), _) = cells(screen, Region::Main, "Two");
    let blank = (col, row - 1);
    select(screen, (blank, (col + 3, row - 1)), 10_000);
    assert_eq!((copied(screen).len(), lit(screen).trim()), (0, ""));
    select(screen, (blank, (col, row)), 12_000);
    assert_eq!(copied(screen), ["T"]);
    assert_eq!(lit(screen), "|T");
}
