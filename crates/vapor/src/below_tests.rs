// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::sync::atomic::Ordering;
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
        self.shown(card.version, (lines > 0).then(|| ROWS - lines));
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
    assert_eq!(rows.read(b"typed"), "typed");
    assert!(requests.try_recv().is_err());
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
    // One for the client.
    let rows = folders();
    assert_eq!(rows.read(b"\x1b[200~one"), "\x1b[200~one");
    rows.wait(PASTE + 1);
    assert_eq!(rows.read(b"\x11"), "");
    assert!(rows.here());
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
    assert_eq!(read("\x1b[<32;3;4M".into()), "");
    assert_eq!(read("\x1b[<0;3;4m".into()), "");
    assert_eq!(read(format!("\x1b[<35;{col};{row}M")), "");
    assert_eq!(read(format!("\x1b[<65;{col};{row}M")), "");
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
    rows.shown(has, Some(ROWS - 4));
    assert_eq!(told.borrow().shows, ["q"]);
    rows.draw();
    assert_eq!(told.borrow().shows, ["r"]);
    rows.resize(0, 0);
    assert!(rows.card(has).unwrap().lines.is_empty());
    // Whatever the terminal had last, it is gone.
    rows.shown(has, None);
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
    b"\x1b[97;5u",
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
