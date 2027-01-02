// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::sync::atomic::Ordering;
use vapor_proto::below::part_of_form;
use vapor_proto::home::{Answer, Client, Given, Need, NeedKind, Refusal, Reply};
use vapor_vt::VtScreen;

const NOW: u64 = 1_797_962_400;
const COLS: u16 = 80;
const ROWS: u16 = 24;
/// Longer than a new row waits before it takes a click or Enter.
pub(crate) const PAUSE: u64 = 500;
/// Every way in which a terminal sends Ctrl+Q.
const CHORDS: [&[u8]; 3] = [b"\x11", b"\x1b[113;5u", b"\x1b[27;5;113~"];

impl Rows {
    /// The time goes by without anybody waiting for it.
    pub(crate) fn wait(&self, ms: u64) {
        self.0.clock.fetch_add(ms, Ordering::Relaxed);
    }

    /// The session asks this, and the terminal shows it.
    pub(crate) fn ask(&self, needs: Vec<Need>) {
        self.set(Asks {
            needs,
            ..Asks::default()
        });
        self.draw();
    }

    pub(crate) fn draw(&self) {
        let card = self.latest();
        let lines = card.lines.len() as u16;
        let pixels = self.state().pixels;
        self.shown(card.version, (lines > 0).then(|| ROWS - lines), pixels);
    }

    pub(crate) fn latest(&self) -> Card {
        self.card(0).unwrap_or_default()
    }

    pub(crate) fn here(&self) -> bool {
        self.state().card.here()
    }

    /// What one read leaves for the client.
    fn read(&self, read: &[u8]) -> String {
        let rest = String::from_utf8(self.sort(read, false)).unwrap();
        self.draw();
        rest
    }

    /// What the client gets while somebody types this, a key every 90 ms.
    fn types(&self, text: &str) -> String {
        let mut client = String::new();
        for key in text.chars().map(String::from) {
            self.wait(90);
            // As the thread that reads the terminal does it.
            if self.listens() {
                client += &self.read(key.as_bytes());
            } else {
                self.passes(key.as_bytes());
                client += &key;
            }
        }
        client
    }

    /// Where this text stands on the terminal, counted from one.
    pub(crate) fn find(&self, text: &str) -> (usize, usize) {
        let lines = self.latest().lines;
        let above = usize::from(ROWS) - lines.len();
        let mut screen = VtScreen::new(lines.len(), COLS.into(), 0);
        for (y, line) in lines.iter().enumerate() {
            screen.feed(format!("\x1b[{};1H{line}", y + 1).as_bytes());
        }
        let rows = screen.visible_lines();
        let found = rows.iter().enumerate().find_map(|(y, row)| {
            let at = row.find(text)?;
            Some((row[..at].chars().count() + 1, above + y + 1))
        });
        found.unwrap_or_else(|| panic!("{text:?} is not in {rows:#?}"))
    }
}

/// A question with these answers, and one's own words.
pub(crate) fn question(id: &str, labels: &[&str]) -> Need {
    let answers = labels.iter().enumerate().map(|(n, label)| Answer {
        id: n.to_string(),
        label: (*label).into(),
        covers: None,
        opens: false,
    });
    let other = Answer {
        id: "other".into(),
        label: "Other…".into(),
        covers: None,
        opens: false,
    };
    Need {
        decision: None,
        id: id.into(),
        kind: NeedKind::Question,
        from: "Tidy the shared folder".into(),
        client: Some(Client::Codex),
        session: Some("tidy".into()),
        mission: None,
        text: "Which folder may I remove?".into(),
        detail: None,
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply: Reply::One {
            answers: answers.chain([other]).collect(),
        },
        since: NOW - 120,
        until: None,
        seen: "1".into(),
    }
}

/// The same as a client asks it with its own tool.
fn native(id: &str, labels: &[&str]) -> Need {
    Need {
        until: Some(NOW + 150),
        seen: format!("question-{id}"),
        ..question(id, labels)
    }
}

/// A terminal whose session asks this, a while ago.
pub(crate) fn asking(needs: Vec<Need>) -> Rows {
    let rows = Rows::default();
    rows.tick(NOW);
    rows.resize(COLS, ROWS);
    rows.ask(needs);
    rows.wait(PAUSE);
    rows
}

pub(crate) fn folders() -> Rows {
    asking(vec![question("q", &["The old builds", "The archive"])])
}

pub(crate) fn answered(request: Option<HomeRequest>) -> Option<Given> {
    match request? {
        HomeRequest::Answer { given, .. } => Some(given),
        other => panic!("{other:?}"),
    }
}

// [queue.person-answers]
#[test]
fn a_question_takes_no_key_by_itself() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    for read in [
        "yes, go on\r",
        "\x1b[A",
        "\x1b[200~two\nlines\x1b[201~",
        "\x03",
        "é",
        "\x1b[I",
        "\x1b[24;1R",
    ] {
        assert_eq!(rows.read(read.as_bytes()), read);
    }
    assert_eq!(rows.sort(b"\x1b", true), b"\x1b");
    assert!(!rows.here());
    assert!(requests.try_recv().is_err());
}

// [queue.person-answers]
#[test]
fn the_chord_turns_to_the_question_and_escape_goes_back() {
    for chord in CHORDS {
        let rows = folders();
        assert_eq!(rows.read(chord), "", "{chord:?}");
        assert!(rows.here());
        assert_eq!(rows.read(b"\x1b[B"), "");
        assert_eq!(rows.sort(b"\x1b", true), b"");
        assert!(!rows.here());
        assert_eq!(rows.read(b"\x1b[B"), "\x1b[B");
    }
    // Without a question the client keeps this key.
    let rows = asking(Vec::new());
    for chord in CHORDS {
        assert_eq!(rows.sort(chord, false), chord);
    }
}

// [queue.person-answers]
/// Codex asks the terminal to say so.
#[test]
fn a_key_that_goes_up_again_does_nothing_below() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read(b"\x11\x1b[113;5:3u"), "");
    for up in [
        "\x1b[13;1:3u",
        "\x1b[27;1:3u",
        "\x1b[1;1:3C",
        "\x1b[120;1:3u",
    ] {
        rows.wait(PAUSE);
        assert_eq!(rows.read(up.as_bytes()), "");
    }
    assert!(rows.here());
    assert!(requests.try_recv().is_err());
    assert_eq!(rows.read(b"\r"), "");
    let given = answered(requests.try_recv().ok());
    assert_eq!(given, Some(Given::One("0".into())));
}

// [queue.answer-once]
#[test]
fn an_answer_goes_out_once_and_the_client_hears_none_of_its_keys() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read(b"\x11"), "");
    rows.wait(PAUSE);
    assert_eq!(rows.read(b"\x1b[C"), "");
    rows.wait(PAUSE);
    assert_eq!(rows.read(b"\r"), "");
    let given = answered(requests.try_recv().ok());
    assert_eq!(given, Some(Given::One("1".into())));
    // The question goes away while the key is still down.
    rows.ask(Vec::new());
    for _ in 0..5 {
        rows.wait(100);
        assert_eq!(rows.sort(b"\r", false), b"");
    }
    rows.wait(PAUSE);
    assert_eq!(rows.sort(b"\r", false), b"\r");
    assert!(requests.try_recv().is_err());
}

#[test]
fn own_words_go_to_the_question_and_the_rest_of_the_read_to_whoever_has_the_keys() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read("draft\x11neither, thanks é".as_bytes()), "draft");
    rows.wait(PAUSE);
    assert_eq!(rows.read(b"\r"), "");
    let given = answered(requests.try_recv().ok());
    assert_eq!(given, Some(Given::Text("neither, thanks é".into())));
    let request = HomeRequest::Later { need: "q".into() };
    let say = "The question is gone.".to_owned();
    let why = Refusal::Gone;
    rows.reply(&request, HomeReply::Refused { why, say });
}

/// The link of a session that opens again is there before its terminal.
#[test]
fn a_question_that_somebody_came_for_waits_for_the_terminal() {
    for (wait, here) in [(PAUSE, true), (20 * PAUSE, true), (21 * PAUSE, false)] {
        let rows = Rows::default();
        rows.set(Asks {
            needs: vec![question("q", &["Yes", "No"])],
            opened: Some("q".into()),
            ..Asks::default()
        });
        rows.wait(wait);
        rows.resize(COLS, ROWS);
        // Much later, what somebody types is for the client.
        assert_eq!(rows.here(), here, "after {wait} ms");
    }
}

#[test]
fn a_paste_stays_with_whoever_got_its_start() {
    let opened = |rows: &Rows, id: &str| {
        rows.set(Asks {
            needs: vec![question(id, &["Yes", "No"])],
            opened: Some(id.into()),
            ..Asks::default()
        });
        rows.draw();
    };
    // Somebody comes from Home in the middle of a paste to the client.
    let rows = folders();
    assert_eq!(rows.read(b"\x1b[200~one\r"), "\x1b[200~one\r");
    opened(&rows, "q");
    assert!(!rows.here());
    assert_eq!(rows.read(b"two\r\x11\x1b[A"), "two\r\x11\x1b[A");
    assert_eq!(rows.read(b"three\x1b[201~"), "three\x1b[201~");
    assert!(rows.here());
    assert_eq!(rows.read(b"x"), "");

    // The same with a paste that began before there was a question.
    let rows = asking(Vec::new());
    assert!(!rows.listens());
    rows.passes(b"\x1b[200~one\r");
    opened(&rows, "q");
    assert!(rows.listens() && !rows.here());
    assert_eq!(rows.read(b"two\x1b[201~"), "two\x1b[201~");
    assert!(rows.here());

    // The question goes away in the middle of a paste to it.
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read(b"\x11\x1b[200~one\r"), "");
    rows.ask(Vec::new());
    rows.wait(PAUSE);
    assert!(rows.listens());
    assert_eq!(rows.read(b"two\r\x1b\x1b[A\r"), "");
    assert_eq!(rows.read(b"three\x1b[201~"), "");
    rows.wait(PAUSE);
    assert_eq!(rows.read(b"typed"), "typed");
    assert!(requests.try_recv().is_err());

    // It goes away just before the paste.
    let rows = folders();
    assert_eq!(rows.read(b"\x11"), "");
    rows.ask(Vec::new());
    rows.wait(300);
    assert_eq!(rows.read(b"\x1b[200~one\r"), "");
    rows.wait(PAUSE);
    assert!(rows.listens());
    assert_eq!(rows.read(b"two\x1b[201~"), "");
    assert_eq!(rows.read(b"x"), "");
    rows.wait(PAUSE);
    assert!(!rows.listens());
    assert_eq!(rows.read(b"typed"), "typed");
}

// [queue.person-answers]
#[test]
fn what_somebody_writes_on_never_reaches_the_client() {
    let labels = ["The old builds", "The archive"];
    let next = question("next", &["Yes", "No"]);
    for first in [question("q", &labels), native("q", &labels)] {
        for begun in ["", "no, ", "no, please "] {
            for then in [Vec::new(), vec![next.clone()]] {
                let rows = asking(vec![first.clone()]);
                let mut requests = rows.requests().unwrap();
                assert_eq!(rows.types(&format!("\x11{begun}")), "");
                rows.ask(then);
                let client = rows.types("never remove the archive\r");
                assert_eq!(client, "", "{:?} after {begun:?}", first.seen);
                assert!(requests.try_recv().is_err());
            }
        }
    }
}

// [queue.person-answers]
#[test]
fn the_keys_stay_below_between_the_questions_of_a_form() {
    let ask = |nth| Need {
        text: format!("{}\nTea or coffee?", part_of_form(nth, 2)),
        ..native(&format!("q{nth}"), &["Tea", "Coffee"])
    };
    let rows = asking(vec![ask(1)]);
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read(b"\x11"), "");
    rows.wait(PAUSE);
    let height = rows.latest().lines.len();
    assert_eq!(rows.read(b"\r"), "");
    let first = answered(requests.try_recv().ok());
    assert_eq!(first, Some(Given::One("0".into())));
    rows.wait(20);
    rows.ask(Vec::new());
    // Somebody is ahead of the next question.
    assert_eq!(rows.read(b"\x1b[C"), "");
    assert_eq!(rows.latest().lines.len(), height);
    rows.wait(40);
    rows.ask(vec![ask(2)]);
    assert_eq!(rows.latest().lines.len(), height);
    for key in ["\x1b[C", "\r"] {
        rows.wait(PAUSE);
        assert_eq!(rows.read(key.as_bytes()), "");
    }
    let second = answered(requests.try_recv().ok());
    assert_eq!(second, Some(Given::One("1".into())));
}

#[test]
fn an_escape_in_pasted_text_never_turns_the_rest_into_keys() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    assert_eq!(rows.read(b"\x11"), "");
    rows.wait(PAUSE);
    assert_eq!(rows.read(b"\x1b[200~a\x1b\x1b[Bb\r\x1b[201~"), "");
    assert!(rows.here());
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_paste_without_an_end_does_not_keep_the_keys_forever() {
    // After a pause, only a separate Ctrl+Q turns to the question.
    for chord in CHORDS {
        let rows = folders();
        assert_eq!(rows.read(b"\x1b[200~one"), "\x1b[200~one");
        rows.wait(PASTE + 1);
        let body = [chord, b"two\r"].concat();
        assert_eq!(rows.read(&body).as_bytes(), body);
        assert!(!rows.here());
        rows.wait(PASTE + 1);
        assert_eq!(rows.read(chord), "");
        assert!(rows.here());
    }
    // One for the question, which goes on without another key.
    let rows = folders();
    assert_eq!(rows.read(b"\x11\x1b[200~one"), "");
    rows.wait(PASTE + 1);
    rows.tick(NOW + 11);
    assert!(rows.here() && !rows.state().parser.pasting());
    assert_eq!(rows.read(b"\x11"), "");
    assert!(!rows.here());
    assert_eq!(rows.read(b"typed"), "typed");
}

// [queue.person-answers]
#[test]
fn a_click_on_an_answer_sends_it_and_leaves_the_keys_with_the_client() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    let (col, row) = rows.find("The archive");
    let click = format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m");
    assert_eq!(rows.read(click.as_bytes()), "");
    let given = answered(requests.try_recv().ok());
    assert_eq!(given, Some(Given::One("1".into())));
    assert!(!rows.here());
    assert_eq!(rows.read(b"typed"), "typed");
}

// [screen.guard]
#[test]
fn a_click_answers_nothing_right_after_another_question_has_moved_the_rows() {
    let first = question("q", &["The old builds", "The archive"]);
    let one = vec![first.clone()];
    let two = vec![first, question("other", &["Yes", "No"])];
    for (was, is) in [(&one, &two), (&two, &one)] {
        for (row, col) in (1..=ROWS).flat_map(|row| [(row, 8), (row, 24), (row, 40)]) {
            let rows = asking(was.clone());
            let mut requests = rows.requests().unwrap();
            let height = rows.latest().lines.len();
            rows.ask(is.clone());
            assert_ne!(rows.latest().lines.len(), height);
            for (later, last) in [(10, 'M'), (80, 'm')] {
                rows.wait(later);
                rows.read(format!("\x1b[<0;{col};{row}{last}").as_bytes());
            }
            assert!(requests.try_recv().is_err(), "{col} {row}");
            assert!(!rows.here(), "{col} {row}");
        }
    }
}

// [screen.select]
#[test]
fn a_click_in_own_words_selects_nothing_before_the_terminal_shows_more_rows() {
    const LONG: &str = "The builds of the last three months, which nothing uses any more";
    // Whoever answers gets more rows than the client can spare.
    let (low, spared) = (12, 6);
    let need = question("q", &[LONG, LONG, LONG]);
    let rows = Rows::default();
    rows.tick(NOW);
    rows.resize(COLS, low);
    let draw = || {
        let card = rows.latest();
        let height = card.lines.len() as u16;
        rows.shown(card.version, Some(low - height), false);
        rows.wait(PAUSE);
        height
    };
    let read = |part: String| assert_eq!(rows.sort(part.as_bytes(), false), b"", "{part:?}");
    let ask = |need| {
        rows.set(Asks {
            needs: vec![need],
            ..Asks::default()
        });
        draw()
    };
    assert_eq!(ask(need.clone()), spared);
    read("\x11use the old one".into());
    assert!(draw() > spared);
    read("\x11".into());
    draw();
    assert_eq!(ask(Need { since: NOW, ..need }), spared);
    for _ in 0..9 {
        read(format!("\x1b[<65;3;{low}M"));
    }
    draw();
    let (col, row) = rows.find("old one");
    let row = row - usize::from(ROWS - low);
    read(format!("\x1b[<0;{col};{row}M"));
    assert!(rows.latest().lines.len() as u16 > spared);
    rows.wait(80);
    read(format!("\x1b[<0;{col};{row}m"));
    draw();
    read("X".into());
    rows.find("use the Xold one");
}

#[test]
fn the_pointer_belongs_to_the_side_where_its_button_went_down() {
    let rows = folders();
    let (col, row) = rows.find("The archive");
    let above = usize::from(rows.state().above.unwrap());
    let read = |part: String| rows.read(part.as_bytes());
    // A click, the wheel, and a move above the question are the client's.
    for part in ["0;3;4M", "0;3;4m", "64;3;4M", "35;3;4M"] {
        let part = format!("\x1b[<{part}");
        assert_eq!(read(part.clone()), part);
    }
    // It selects text and ends below: for the client that is its last row.
    assert_eq!(read("\x1b[<0;3;4M".into()), "\x1b[<0;3;4M");
    let last = format!("\x1b[<32;{col};{above}M");
    assert_eq!(read(format!("\x1b[<32;{col};{row}M")), last);
    let last = format!("\x1b[<0;{col};{above}m");
    assert_eq!(read(format!("\x1b[<0;{col};{row}m")), last);
    // The other way around, the client hears nothing.
    let (col, row) = rows.find("Question");
    assert_eq!(read(format!("\x1b[<0;{col};{row}M")), "");
    assert_eq!(read(format!("\x1b[<32;{col};4M")), "");
    assert_eq!(read(format!("\x1b[<0;{col};4m")), "");
    // Up there is nothing of the question, so that was no click on its first row.
    assert!(!rows.here());
    assert_eq!(read(format!("\x1b[<35;{col};{row}M")), "");
    assert_eq!(read(format!("\x1b[<65;{col};{row}M")), "");
    assert!(!rows.here());
    for up in ['M', 'm'] {
        assert_eq!(read(format!("\x1b[<0;{col};{row}{up}")), "");
    }
    assert!(rows.here());
}

// [screen.select]
#[test]
fn a_drag_over_own_words_goes_on_above_the_question() {
    let rows = folders();
    rows.read(b"\x11");
    rows.wait(PAUSE);
    assert_eq!(rows.types("fix the upload"), "");
    rows.wait(PAUSE);
    let (col, row) = rows.find("upload");
    for part in [
        format!("\x1b[<0;{col};{row}M"),
        // Up here stands the client, and it must not hear of the button.
        format!("\x1b[<32;{col};2M"),
        format!("\x1b[<0;{col};2m"),
    ] {
        assert_eq!(rows.read(part.as_bytes()), "", "{part:?}");
        rows.wait(200);
    }
    // The first Ctrl+C copies, and only the second one goes back to the client.
    assert_eq!(rows.read(b"\x03"), "");
    assert_eq!(rows.copied().as_deref(), Some("fix the u"));
    assert_eq!(rows.copied(), None);
    assert!(rows.here());
    assert_eq!(rows.read(b"\x03"), "");
    assert!(!rows.here());
    assert_eq!(rows.read(b"\x03"), "\x03");
}

// [screen.select]
#[test]
fn a_selection_beyond_the_rows_in_view_goes_on_while_the_pointer_rests() {
    // The clock on the wall hasn't moved, and the rows come nevertheless.
    let come = |rows: &Rows, times: u32| {
        let mut drawn = 0;
        for _ in 0..times {
            rows.wait(60);
            let before = rows.latest().version;
            rows.tick(NOW);
            drawn += u32::from(rows.latest().version > before);
            rows.draw();
        }
        drawn
    };
    let lines: Vec<_> = (1..=14).map(|line| format!("{line:02}")).collect();
    for goes_up in [false, true] {
        let rows = folders();
        rows.read(b"\x11");
        rows.wait(PAUSE);
        // More lines than one paste shows without folding them.
        for part in lines.chunks(7) {
            let part = part.join("\n");
            rows.read(format!("\x1b[200~{part}\n\x1b[201~").as_bytes());
        }
        rows.wait(PAUSE);
        let (first, row) = rows.find("14");
        let col = first + 1;
        rows.read(format!("\x1b[<0;{col};{row}M").as_bytes());
        rows.wait(200);
        rows.read(format!("\x1b[<32;{col};2M").as_bytes());
        if goes_up {
            // The button goes up above the question, and that ends it.
            assert_eq!(come(&rows, 1), 1);
            rows.read(format!("\x1b[<0;{col};2m").as_bytes());
            rows.draw();
            assert_eq!(come(&rows, 20), 0);
            continue;
        }
        let drawn = come(&rows, 20);
        assert!((2..=13).contains(&drawn), "{drawn}");
        rows.find("01");
        assert_eq!(rows.read(b"\x03"), "");
        assert_eq!(rows.copied(), Some(lines.join("\n")));
    }
}

#[test]
fn a_button_that_went_down_on_an_answer_never_goes_up_for_the_client() {
    let rows = folders();
    let (col, row) = rows.find("The archive");
    assert_eq!(rows.read(format!("\x1b[<0;{col};{row}M").as_bytes()), "");
    // Somebody answers it elsewhere meanwhile.
    rows.ask(Vec::new());
    assert_eq!(
        rows.latest(),
        Card {
            version: rows.latest().version,
            ..Card::default()
        }
    );
    // Somebody holds the button for longer than a second press has to wait.
    rows.wait(PAUSE);
    for part in ["\x1b[<32;3;4M", "\x1b[<0;3;4m"] {
        assert!(rows.listens());
        assert_eq!(rows.read(part.as_bytes()), "", "{part:?}");
    }
    assert!(!rows.listens());
}

#[test]
fn a_terminal_that_counts_in_pixels_points_at_the_same_answer() {
    let rows = folders();
    let mut requests = rows.requests().unwrap();
    let above = ROWS - rows.latest().lines.len() as u16;
    rows.shown(rows.latest().version, Some(above), true);
    let (col, row) = rows.find("The archive");
    let (x, y) = (col * 16 - 3, row * 34 - 9);
    let click = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
    // Nobody has said yet how large a cell is.
    assert_eq!(rows.read(click.as_bytes()), click);
    rows.passes(b"\x1b[6;0;0t\x1b[6;34;16t\x1b[4;816;1280t");
    // One in the client stays the same, and a drag from there ends in its last row.
    let last = above * 34;
    let press = format!("\x1b[<0;77;{last}M");
    assert_eq!(rows.read(press.as_bytes()), press);
    let drag = format!("\x1b[<32;78;{}M", last + 1);
    assert_eq!(rows.read(drag.as_bytes()), format!("\x1b[<32;78;{last}M"));
    assert_eq!(rows.read(b"\x1b[<0;78;3m"), "\x1b[<0;78;3m");
    assert!(requests.try_recv().is_err());
    assert_eq!(rows.read(click.as_bytes()), "");
    let given = answered(requests.try_recv().ok());
    assert_eq!(given, Some(Given::One("1".into())));
}

#[test]
fn what_the_terminal_says_goes_to_the_client_while_somebody_answers() {
    let rows = folders();
    rows.read(b"\x11");
    rows.read(b"both, ");
    for report in [
        "\x1b[I",
        "\x1b[O",
        "\x1b[24;1R",
        "\x1b[?62;4;6;22c",
        "\x1b]11;rgb:ffff/ffff/ffff\x07",
        "\x1bP>|XTerm(379)\x1b\\",
        "\x1b_Gi=31;OK\x1b\\",
    ] {
        assert_eq!(rows.read(report.as_bytes()), report);
        // Its rest never came.
        let half = &report.as_bytes()[..report.len() - 1];
        if half.len() > 2 {
            assert_eq!(rows.sort(half, true), half, "{report:?}");
        }
    }
    rows.read(b"thanks");
    assert!(rows.here());
    rows.find("both, thanks");
}

#[test]
fn a_button_that_went_down_before_the_question_came_goes_up_for_the_client() {
    let rows = asking(Vec::new());
    rows.passes(b"\x1b[<0;5;23M");
    rows.ask(vec![question("q", &["Yes", "No"])]);
    let above = rows.state().above.unwrap();
    assert!(above < 23);
    let up = format!("\x1b[<0;5;{above}m");
    assert_eq!(rows.read(b"\x1b[<0;5;23m"), up);
}

pub(crate) fn details() -> Details {
    Details {
        session: vapor_home::sample::busy().sessions.remove(0),
        answered: false,
        login_code: String::new(),
        agents: None,
        fuel: vec![],
        limits: vec![],
        live: vec![],
        chapters: vec![],
        earlier: 0,
        mission: None,
        mission_needs_you: false,
        log: None,
        assignment: None,
        members: vec![],
        work: vec![],
        work_unavailable: false,
    }
}

// [sessions.live] [terminal.safe] Observe each report where it already
// passes through the wrapper. Edits and incomplete reports stay untouched.
#[test]
fn the_clients_color_reports_reach_its_editor_unchanged() {
    let rows = Rows::terminal(Depth::Full, true);
    rows.tick(NOW);
    rows.resize(COLS, ROWS);
    rows.details(Some(details()));
    let first = rows.latest();
    assert!(first.icon.is_some());
    for part in ["\x1b]11;rgb:x/y/z\x07", "\x1b]11;rgb:10", "a"] {
        assert_eq!(rows.read(part.as_bytes()), part);
    }
    let ink = "\x1b]10;rgb:dd/dd/dd\x1b\\";
    let paper = "\x1b]11;rgb:10/13/15\x07";
    assert_eq!(rows.read(ink.as_bytes()), ink);
    assert_eq!(rows.state().ink, Some(Rgb([221; 3])));
    assert!(rows.state().paper.is_none());
    rows.passes(paper.as_bytes());
    let shaded = rows.latest();
    assert_ne!(shaded.lines, first.lines);
    assert_eq!(shaded.icon, first.icon);
    let pasted = "\x1b[200~\x1b]11;rgb:ff/ff/ff\x07\x1b[201~";
    assert_eq!(rows.read(pasted.as_bytes()), pasted);
    assert_eq!(rows.state().paper, Some(Rgb([16, 19, 21])));
    assert!(rows.card(shaded.version).is_none());
}

// [sessions.live]
#[test]
fn only_a_visible_summary_takes_f6_and_never_a_clients_paste_or_ctrl_q() {
    let rows = Rows::default();
    rows.tick(NOW);
    rows.resize(COLS, ROWS);
    let f6 = "\x1b[17~";
    assert_eq!(rows.read(f6.as_bytes()), f6);
    rows.details(Some(details()));
    rows.draw();
    let version = rows.latest().version;
    rows.tick(NOW + 1);
    rows.details(Some(details()));
    assert!(rows.card(version).is_none());
    assert_eq!(rows.read(b"\x11"), "\x11");
    let paste = format!("\x1b[200~{f6}\x11\r\x1b[201~");
    assert_eq!(rows.read(paste.as_bytes()), paste);
    assert!(!rows.here());
    assert_eq!(rows.read(f6.as_bytes()), "");
    assert!(rows.here());
    assert_eq!(rows.read(b"\x1b[6~\r"), "");
    assert_eq!(rows.read(b"\x1b[27u"), "");
    assert!(!rows.here());
    assert_eq!(rows.read(b"x"), "x");
    rows.details(None);
    assert_eq!(rows.read(f6.as_bytes()), f6);
}

// [queue.first]
#[test]
fn home_hears_of_a_question_only_once_the_terminal_shows_it() {
    let rows = Rows::default();
    let told = rows.told();
    rows.tick(NOW);
    rows.set(Asks {
        needs: vec![question("q", &["Yes", "No"])],
        ..Asks::default()
    });
    // No size, so no rows, and every key goes on.
    assert!(rows.latest().lines.is_empty());
    assert_eq!(rows.sort(b"\x11", false), b"\x11");
    rows.resize(COLS, ROWS);
    assert!(told.borrow().shows.is_empty());
    rows.draw();
    assert_eq!(told.borrow().shows, ["q"]);
    let has = rows.latest().version;
    assert_eq!(rows.card(has), None);
    // Another question is in the terminal only once it is drawn, and the first one until then.
    rows.set(Asks {
        needs: vec![question("r", &["Now", "Tonight"])],
        ..Asks::default()
    });
    assert_eq!(told.borrow().shows, ["q"]);
    rows.shown(has, Some(ROWS - 4), false);
    assert_eq!(told.borrow().shows, ["q"]);
    rows.draw();
    assert_eq!(told.borrow().shows, ["r"]);
    rows.resize(0, 0);
    assert!(rows.card(has).unwrap().lines.is_empty());
    // Whatever the terminal had last, it is gone.
    rows.shown(has, None, false);
    assert!(told.borrow().shows.is_empty());
}

#[test]
fn one_link_takes_the_answers_and_a_hint_reaches_it() {
    let rows = folders();
    assert!(rows.requests().is_some());
    assert!(rows.requests().is_none());
    let mut told = rows.told();
    told.mark_unchanged();
    rows.hint();
    assert!(told.has_changed().unwrap());
}

/// Parts that mean the same however the terminal's reads cut them.
pub(crate) const PARTS: &[&[u8]] = &[
    b"a",
    b"/new\r",
    "é".as_bytes(),
    b"\x03",
    b"\t",
    b"\x1b[A",
    b"\x1b[1;5C",
    b"\x1bOP",
    b"\x1b[17~",
    b"\x1b[57369u",
    b"\x1b[97;5u",
    b"\x1b[97;1:3u",
    b"\x1b[I",
    b"\x1b[24;1R",
    b"\x1b[<35;10;5M",
    b"\x1b[<64;10;5M",
    b"\x1b]11;rgb:ffff/ffff/ffff\x07",
    b"\x1b[200~two\nlines\x1b[201~",
];

proptest! {
    #[test]
    fn a_question_that_only_stands_there_changes_nothing_for_the_client(
        picks in prop::collection::vec(prop::sample::select(PARTS), 0..12),
    ) {
        let rows = folders();
        let stream = picks.concat();
        prop_assert_eq!(rows.sort(&stream, false), stream);
    }

    #[test]
    fn without_a_question_any_bytes_pass(stream in prop::collection::vec(any::<u8>(), 0..96)) {
        let rows = asking(Vec::new());
        prop_assert_eq!(rows.sort(&stream, false), stream);
    }

    #[test]
    fn with_the_keys_below_the_client_gets_reports_only(
        picks in prop::collection::vec(prop::sample::select(PARTS), 0..12),
    ) {
        let rows = asking(vec![question("q", &["Yes", "No"])]);
        prop_assert_eq!(rows.sort(b"\x11", false), b"");
        // Ctrl+C goes back to the client, and Enter can send.
        let picks: Vec<_> = picks
            .into_iter()
            .filter(|part| !part.contains(&3) && !part.contains(&b'\r'))
            .collect();
        let rest = rows.sort(&picks.concat(), false);
        let kinds: Vec<_> = terminal_inputs(&rest).map(|(kind, _)| kind).collect();
        prop_assert!(!kinds.contains(&TerminalInput::Keys), "{:?}", rest);
    }
}
