// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Shows what the session asks through Vapor in the last rows of its terminal.
//!
//! Everything for the terminal goes through [`Docked`], which keeps those rows. The client has a
//! terminal that ends above them. Without a question it has all of it, and the terminal gets
//! every byte as the client sent it.

use super::*;
use crate::below::{Card, Rows};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use vapor_vt::{Dock, rows_below_cursor};

/// How long the client has to finish a frame before its terminal gets more or fewer rows.
const PATIENCE: Duration = Duration::from_millis(300);
/// A client that is silent for so long isn't about to end what it has left open.
const SILENCE: Duration = Duration::from_millis(100);

/// The person's terminal, for the client and for the rows below it.
pub(super) struct Docked<W: Write> {
    host: W,
    dock: Dock,
    rows: Rows,
    /// The latest card, and the version of the one that the terminal has.
    card: Card,
    drawn: u64,
    /// What somebody copied in the card, for the clipboard of their terminal.
    copied: Option<String>,
    /// The whole terminal, and how many rows the card had when it was laid out there.
    laid: Option<(TermSize, usize)>,
    /// The terminal has had other sizes since then. These are the fewest rows, and the width of
    /// another one if any was different.
    other: Option<TermSize>,
    /// Since when that has been out of date.
    late: Option<Instant>,
    /// Since when the client has been silent, once [`Self::fit`] has seen that it is.
    silent: Option<Instant>,
    /// The rows that [`host_tty`] gives back if this program ends at once.
    taken: Option<(u16, u16)>,
    /// What the terminal gets next.
    bytes: Vec<u8>,
    /// Whether the terminal got anything since its last flush.
    unflushed: bool,
    /// The size of the terminal as it is, also while no [`Self::fit`] can follow it.
    pub(super) size: Option<SizeSource>,
}

/// What the client has of the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fit {
    pub(super) size: TermSize,
    /// The terminal has moved the client's picture, so the client has to draw it again even if
    /// its size is the same.
    pub(super) moved: bool,
}

impl<W: Write> Docked<W> {
    pub(super) fn new(host: W, rows: Rows) -> Self {
        Self {
            host,
            dock: Dock::default(),
            rows,
            card: Card::default(),
            drawn: 0,
            copied: None,
            laid: None,
            other: None,
            late: None,
            silent: None,
            taken: None,
            bytes: Vec::new(),
            unflushed: false,
            size: None,
        }
    }

    /// The terminal has these modes from an earlier copy of this program.
    pub(super) fn adopt(&mut self, modes: &[u8]) {
        self.dock.pass(modes, &mut Vec::new());
    }

    /// Whether anything stands below the client.
    pub(super) fn has_rows(&self) -> bool {
        self.dock.rows() > 0
    }

    /// Follows the size of the terminal and of the card. `looks` says that the client draws for
    /// another size at the moment, and the terminal keeps its picture.
    pub(super) fn fit(
        &mut self,
        whole: TermSize,
        screen: &VtScreen,
        looks: bool,
        now: Instant,
    ) -> io::Result<Fit> {
        self.rows.resize(whole.cols, whole.rows);
        self.has_size(whole);
        if self.other.is_some() {
            self.rows.again();
        }
        self.look();
        let mut moved = false;
        if self.other.is_none() && self.laid == Some((whole, self.card.lines.len())) {
            self.late = None;
        } else {
            let resized = self.other.is_some();
            let late = self.is_late(now);
            let rests = self.dock.free() && screen.frame_complete();
            // A terminal of another size has forgotten where the client's part ends.
            if self.dock.between() && (resized || rests || late) {
                let had_rows = self.has_rows();
                let below = if looks { 0 } else { rows_below_cursor(screen) };
                self.clear(below);
                self.lay_out(whole, below);
                moved = resized && (had_rows || self.has_rows());
            }
        }
        let silent = *self.silent.get_or_insert(now);
        if now.saturating_duration_since(silent) >= SILENCE {
            self.dock.insist(&mut self.bytes);
        }
        self.flush_at(now)?;
        let rows = whole.rows.saturating_sub(self.dock.rows()).max(1);
        let size = TermSize { rows, ..whole };
        Ok(Fit { size, moved })
    }

    /// The terminal has this size, whether or not anybody can follow it yet.
    fn has_size(&mut self, size: TermSize) {
        let Some((whole, _)) = self.laid else {
            return;
        };
        if size == whole && self.other.is_none() {
            return;
        }
        let other = self.other.get_or_insert(size);
        other.rows = other.rows.min(size.rows);
        if size.cols != whole.cols {
            other.cols = size.cols;
        }
    }

    /// The old lines have moved with each size that the terminal has had. In the lowest one, they
    /// came the closest to the client's cursor.
    fn clear(&mut self, below: u16) {
        if let Some(other) = self.other.take() {
            let size = (other.rows, other.cols);
            self.dock.moved(size, below, &mut self.bytes);
        }
    }

    /// Whether the client has had its time to finish a frame.
    fn is_late(&mut self, now: Instant) -> bool {
        now.saturating_duration_since(*self.late.get_or_insert(now)) >= PATIENCE
    }

    /// Takes the latest card.
    fn look(&mut self) {
        self.rows.tick(now_secs());
        if let Some(card) = self.rows.card(self.card.version) {
            self.card = card;
            self.copied = self.rows.copied().or(self.copied.take());
        }
    }

    fn lay_out(&mut self, whole: TermSize, below: u16) {
        let size = (whole.rows, whole.cols);
        let Card { lines, keys, .. } = &self.card;
        self.dock.icon(self.card.icon);
        self.dock.keep(size, below, lines, *keys, &mut self.bytes);
        self.laid = Some((whole, lines.len()));
        self.drawn = self.card.version;
        (self.other, self.late) = (None, None);
    }

    /// The client gets the whole terminal, until the next [`Self::fit`].
    pub(super) fn give_back(&mut self) -> io::Result<()> {
        if let Some((whole, _)) = self.laid.take() {
            let size = self.other.unwrap_or(whole);
            self.clear(0);
            self.dock.icon(None);
            self.dock
                .keep((size.rows, size.cols), 0, &[], false, &mut self.bytes);
        }
        self.rows.shown(self.drawn, None, self.dock.pixels());
        self.flush()
    }

    /// The client has ended, perhaps in the middle of a sequence.
    pub(super) fn end(&mut self) -> io::Result<()> {
        self.dock.end(&mut self.bytes);
        self.rows.resize(0, 0);
        self.give_back()
    }

    /// Also draws a card that has changed. Only [`Self::fit`] can give it more or fewer rows,
    /// and a change of login can keep the session from there for minutes. Until then, the card
    /// makes do with the rows that it has.
    fn flush_at(&mut self, now: Instant) -> io::Result<()> {
        self.look();
        let lines = self.card.lines.len();
        if let Some((_, rows)) = self.laid
            && self.drawn != self.card.version
            && (lines == rows || self.is_late(now))
        {
            let Card { lines, keys, .. } = &self.card;
            // The dock clips extra rows from the top, where the icon lives.
            self.dock
                .icon(self.card.icon.filter(|_| lines.len() <= rows));
            self.dock.draw(lines, *keys, &mut self.bytes);
            self.drawn = self.card.version;
        }
        // In the middle of a sequence of the client, the terminal would take it for a part of
        // that.
        if self.dock.between()
            && let Some(text) = self.copied.take()
        {
            let copy = format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(text));
            self.bytes.extend_from_slice(copy.as_bytes());
        }
        self.send()?;
        if self.unflushed {
            self.host.flush()?;
            self.unflushed = false;
        }
        let Some((whole, rows)) = self.laid else {
            return Ok(());
        };
        if let Some(size) = self.size.as_ref().and_then(|size| size()) {
            self.has_size(size);
        }
        if self.other.is_some() {
            // The terminal has moved the rows, and nobody can tell how far. They don't come back
            // with its old size.
            self.rows.lost();
        } else if lines <= rows && !self.dock.waits() {
            // Nobody can answer what they see only a part of.
            let above = self.has_rows().then(|| whole.rows - self.dock.rows());
            self.rows.shown(self.drawn, above, self.dock.pixels());
        }
        Ok(())
    }

    fn send(&mut self) -> io::Result<()> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        // This program can end at any moment, also between these two.
        let taken = self.dock.left_behind();
        if taken.is_some() && taken != self.taken {
            host_tty::takes(taken);
        }
        self.unflushed = true;
        if let Some(id) = self.dock.shown_icon() {
            host_tty::icon(id);
        }
        self.host.write_all(&self.bytes)?;
        if self.dock.shown_icon().is_none() {
            host_tty::icon(0);
        }
        if taken.is_none() && self.taken.is_some() {
            host_tty::takes(None);
        }
        self.taken = taken;
        self.bytes.clear();
        Ok(())
    }
}

impl<W: Write> Write for Docked<W> {
    fn write(&mut self, output: &[u8]) -> io::Result<usize> {
        self.silent = None;
        self.dock.pass(output, &mut self.bytes);
        self.send()?;
        Ok(output.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_at(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::below::tests::{PAUSE, answered, question};
    use std::sync::{Arc, Mutex};
    use vapor_proto::below::{Asks, part_of_form};
    use vapor_proto::home::{Given, Need};

    const WHOLE: TermSize = TermSize { rows: 24, cols: 80 };
    const FOLDERS: [&str; 2] = ["The old builds", "The archive"];
    /// Each of these has a row of its own.
    const APART: [&str; 2] = [
        "Remove the old builds of last year and keep the rest of the folder",
        "Remove the archive with all of its photos and keep the rest of it",
    ];

    /// A client, and the person's terminal.
    struct Pane {
        docked: Docked<Vec<u8>>,
        rows: Rows,
        client: VtScreen,
        terminal: VtScreen,
        whole: Arc<Mutex<TermSize>>,
        now: Instant,
    }

    impl Pane {
        fn new() -> Self {
            let rows = Rows::default();
            let screen = || VtScreen::new(WHOLE.rows.into(), WHOLE.cols.into(), 100);
            let whole = Arc::new(Mutex::new(WHOLE));
            let mut docked = Docked::new(Vec::new(), rows.clone());
            let size = Arc::clone(&whole);
            docked.size = Some(Arc::new(move || Some(*size.lock().unwrap())));
            Self {
                docked,
                rows,
                client: screen(),
                terminal: screen(),
                whole,
                now: Instant::now(),
            }
        }

        /// The person's window gets another size.
        fn resize(&mut self, rows: u16, cols: u16) {
            *self.whole.lock().unwrap() = TermSize { rows, cols };
            self.terminal.resize(rows.into(), cols.into());
        }

        /// The session has a question with these answers.
        fn asks(&mut self, id: &str, answers: [&str; 2]) {
            self.rows.set(Asks {
                needs: vec![question(id, &answers)],
                ..Asks::default()
            });
        }

        /// What the terminal has got since the last time.
        fn arrives(&mut self) -> String {
            let bytes = std::mem::take(&mut self.docked.host);
            self.terminal.feed(&bytes);
            String::from_utf8(bytes).unwrap()
        }

        fn draw(&mut self, output: &str) -> String {
            self.client.feed(output.as_bytes());
            self.docked.write_all(output.as_bytes()).unwrap();
            self.docked.flush_at(self.now).unwrap();
            self.arrives()
        }

        /// A change of login goes on for these milliseconds, in which the loop stands still.
        fn switch(&mut self, later: u64) -> String {
            self.now += Duration::from_millis(later);
            self.draw("")
        }

        /// The session's loop comes around after this many milliseconds.
        fn turn(&mut self, later: u64) -> Fit {
            self.now += Duration::from_millis(later);
            let whole = *self.whole.lock().unwrap();
            let fit = self
                .docked
                .fit(whole, &self.client, false, self.now)
                .unwrap();
            let size = (usize::from(fit.size.rows), usize::from(fit.size.cols));
            if size != (self.client.rows(), self.client.cols()) {
                self.client.resize(size.0, size.1);
            }
            fit
        }

        fn key(&mut self, read: &[u8]) {
            self.rows.wait(PAUSE);
            assert_eq!(self.rows.sort(read, false), b"");
        }

        /// A click on the row where the terminal has these words. Says whether the client got it.
        fn click(&mut self, words: &str) -> bool {
            let rows = self.terminal.visible_lines();
            let at = rows.iter().position(|row| row.contains(words)).unwrap() + 1;
            let click = format!("\x1b[<0;10;{at}M\x1b[<0;10;{at}m");
            let rest = self.rows.sort(click.as_bytes(), false);
            assert!(rest.is_empty() || rest == click.as_bytes());
            !rest.is_empty()
        }

        fn shows(&self) -> Vec<String> {
            self.rows.told().borrow().shows.clone()
        }

        fn text(&self) -> String {
            self.terminal.visible_lines().join("\n")
        }
    }

    #[test]
    fn without_a_question_the_terminal_gets_every_byte_as_the_client_sent_it() {
        let mut pane = Pane::new();
        for output in [
            "\x1b[?1049h\x1b[2J\x1b[r\x1b[24;1H",
            "\x1b7half a \x1b[3",
            "1mframe\x1b8\x1b]8;;https://a.b\x07",
            "\x1b[?25l\x1b[99;1Hlast row\x1bc",
        ] {
            assert_eq!(pane.draw(output), output);
            for later in [0, 400] {
                let fit = pane.turn(later);
                assert_eq!((fit.size, fit.moved), (WHOLE, false));
                assert_eq!(pane.arrives(), "");
            }
        }
        // The window has another size for a moment, and then one that stays.
        for rows in [20, WHOLE.rows, 30] {
            pane.resize(rows, WHOLE.cols);
            assert_eq!(pane.switch(100), "");
            if rows != 20 {
                let fit = pane.turn(100);
                assert_eq!((fit.size, fit.moved), (TermSize { rows, ..WHOLE }, false));
                assert_eq!(pane.arrives(), "");
            }
        }
        pane.docked.end().unwrap();
        assert_eq!(pane.arrives(), "");
    }

    /// The session looks for a new card at each step of a change of login.
    #[test]
    fn the_terminal_is_flushed_only_after_something_new() {
        #[derive(Default)]
        struct Host(Vec<&'static str>);
        impl Write for Host {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.push("write");
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.push("flush");
                Ok(())
            }
        }
        let mut docked = Docked::new(Host::default(), Rows::default());
        docked.flush().unwrap();
        assert!(docked.host.0.is_empty());
        docked.write_all(b"Building").unwrap();
        for _ in 0..2 {
            docked.flush().unwrap();
            assert_eq!(docked.host.0, ["write", "flush"]);
        }
    }

    /// A signal looks for these rows in a place that all sessions of a program share, so this
    /// session has a program of its own.
    #[test]
    fn a_program_that_ends_at_once_can_give_the_rows_back() {
        const ALONE: &str = "VAPOR_TEST_ROWS_TO_GIVE_BACK";
        if std::env::var_os(ALONE).is_none() {
            let name = "swap::dock::tests::a_program_that_ends_at_once_can_give_the_rows_back";
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name, "--exact"])
                .env(ALONE, "1")
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(ended.success());
            return;
        }
        let mut pane = Pane::new();
        pane.draw("Building\r\n> ");
        pane.turn(0);
        assert_eq!(host_tty::taken(), None);
        pane.asks("q", FOLDERS);
        let above = pane.turn(0).size.rows;
        assert_eq!(host_tty::taken(), Some((above + 1, WHOLE.rows)));
        pane.docked.end().unwrap();
        assert_eq!(host_tty::taken(), None);
    }

    // [sessions.live] A preview that wraps, disappears, or gives a row
    // to live work must not make the client move its prompt.
    #[test]
    fn updates_below_the_prompt_do_not_resize_the_client() {
        use vapor_proto::home::{Client, Live, SessionState};

        for cols in [40, 60, 80, 160] {
            for (rows, reserved) in [(8, 1), (14, 2), (24, 2), (30, 3)] {
                let mut pane = Pane::new();
                pane.resize(rows, cols);
                let mut data = crate::below::tests::details();
                data.session.client = Client::Codex;
                data.session.state = SessionState::Done;
                data.answered = true;
                data.session.summary = "The tests passed. ".repeat(15);
                pane.rows.details(Some(data.clone()));
                let initial = pane.turn(0).size;
                pane.arrives();
                assert_eq!(initial.rows, rows - reserved);
                pane.draw(&format!("\x1b[{};1H> draft", initial.rows));
                let cursor = pane.terminal.cursor();
                for (words, running) in [
                    ("Saved", false),
                    ("", false),
                    ("", true),
                    ("Saved", true),
                    ("Finished", false),
                ] {
                    data.session.summary = words.into();
                    data.session.state = if running {
                        SessionState::Working
                    } else {
                        SessionState::Done
                    };
                    data.answered = !running;
                    data.live = if running {
                        vec![Live::Doing("Testing".into())]
                    } else {
                        vec![]
                    };
                    pane.rows.details(Some(data.clone()));
                    let fit = pane.turn(1000);
                    pane.arrives();
                    assert_eq!(
                        fit.size, initial,
                        "{cols}x{rows}, {words:?}, running={running}"
                    );
                    assert!(!fit.moved);
                    assert_eq!(pane.terminal.cursor(), cursor);
                    let visible = pane.terminal.visible_lines();
                    assert_eq!(visible[usize::from(initial.rows) - 1], "> draft");
                    let text = visible.join("\n");
                    assert!(!text.contains("tests passed"));
                    if words.is_empty() {
                        assert!(!text.contains("Saved"));
                        assert_eq!(text.contains("Testing"), running);
                    } else {
                        assert!(text.contains(words));
                    }
                    assert_eq!(pane.turn(0).size, initial);
                    assert!(pane.arrives().is_empty());
                }
                if rows == 30 && cols >= 60 {
                    // Spare space has no action. The visible preview does.
                    pane.key(b"\x1b[<0;10;30M\x1b[<0;10;30m");
                    assert_eq!(pane.turn(0).size, initial);
                    pane.arrives();
                    assert!(!pane.click("Finished"));
                    assert!(pane.turn(0).size.rows < initial.rows);
                    pane.arrives();
                    pane.key(b"\x1b[17~");
                    assert_eq!(pane.turn(0).size, initial);
                    pane.arrives();
                }
                pane.rows.details(None);
                assert_eq!(pane.turn(0).size, TermSize { rows, cols });
                pane.arrives();
                assert!(!pane.text().contains("Finished"));
            }
        }
    }

    // [queue.first]
    #[test]
    fn a_question_has_the_last_rows_until_it_is_answered() {
        let mut pane = Pane::new();
        let mut requests = pane.rows.requests().unwrap();
        pane.draw("Building\r\n> ");
        pane.asks("q", FOLDERS);
        let fit = pane.turn(0);
        pane.arrives();
        assert!(fit.size.rows < WHOLE.rows - 2 && !fit.moved);
        assert_eq!(pane.shows(), ["q"]);
        let above = usize::from(fit.size.rows);
        // The client fills its own part, and the question stays.
        for _ in 0..40 {
            pane.draw("line\r\n");
        }
        let rows = pane.terminal.visible_lines();
        assert!(rows[..above - 1].iter().all(|row| row == "line"));
        assert!(rows[above..].join("\n").contains("The archive"));

        // Its keys show before the loop comes around again.
        pane.key(b"\x11");
        assert!(!pane.text().contains("back"));
        assert_eq!(pane.draw("").matches("back").count(), 1);
        assert!(pane.text().contains("back"));
        pane.key(b"\x1b[C");
        pane.draw("");
        pane.key(b"\r");
        let given = answered(requests.try_recv().ok());
        assert_eq!(given, Some(Given::One("1".into())));

        let fit = pane.turn(0);
        pane.arrives();
        assert_eq!((fit.size, fit.moved), (WHOLE, false));
        assert!(pane.shows().is_empty());
        assert!(!pane.text().contains("The archive"));
        for _ in 0..40 {
            pane.draw("more\r\n");
        }
        let rows = pane.terminal.visible_lines();
        assert!(rows[..23].iter().all(|row| row == "more"), "{rows:#?}");
    }

    #[test]
    fn the_rows_wait_for_a_whole_frame_but_not_for_ever() {
        for begun in ["\x1b[?2026hhalf", "\x1b7\x1b[3;3Hhalf"] {
            let mut pane = Pane::new();
            pane.draw(begun);
            pane.asks("q", FOLDERS);
            for later in [0, 200, 99] {
                assert_eq!(pane.turn(later).size, WHOLE, "{begun:?}");
                assert_eq!(pane.arrives(), "");
            }
            assert_ne!(pane.turn(1).size, WHOLE, "{begun:?}");
        }
        // Nothing can stand in the middle of a sequence.
        let mut pane = Pane::new();
        pane.draw("\x1b]0;half a ti");
        pane.asks("q", FOLDERS);
        for later in [0, 5000] {
            assert_eq!(pane.turn(later).size, WHOLE);
            assert_eq!(pane.arrives(), "");
        }
        assert!(pane.shows().is_empty());
        pane.draw("tle\x07");
        assert_ne!(pane.turn(0).size, WHOLE);
        assert_eq!(pane.shows(), ["q"]);
    }

    #[test]
    fn a_terminal_of_another_size_moves_the_clients_picture() {
        let mut pane = Pane::new();
        pane.asks("q", FOLDERS);
        let taken = WHOLE.rows - pane.turn(0).size.rows;
        pane.arrives();
        for (rows, cols) in [(30, 80), (30, 70), (24, 80)] {
            pane.resize(rows, cols);
            let fit = pane.turn(0);
            pane.arrives();
            let size = TermSize {
                rows: rows - taken,
                cols,
            };
            assert_eq!((fit.size, fit.moved), (size, true));
            let shown = pane.terminal.visible_lines();
            let last = shown[usize::from(size.rows)..].join("\n");
            assert!(last.contains("The archive"), "{shown:#?}");
            // The next turn has nothing to do.
            assert!(!pane.turn(20).moved);
            assert_eq!(pane.arrives(), "");
        }
    }

    // [queue.person-answers]
    #[test]
    fn an_answer_needs_a_question_that_the_terminal_has() {
        // The other one has as many rows, or more of them.
        let long = "A much longer answer that leaves no room for another one beside it";
        for (answers, more) in [
            (["The new builds", "The library"], false),
            ([long, long], true),
        ] {
            let mut pane = Pane::new();
            let mut requests = pane.rows.requests().unwrap();
            pane.asks("q", FOLDERS);
            pane.turn(0);
            pane.key(b"\x11");
            let size = pane.turn(0).size;
            pane.draw("\x1b]0;half a ti");
            // It takes the place of the first one, and the terminal can't get it yet.
            pane.asks("r", answers);
            pane.draw("t");
            pane.turn(0);
            pane.key(b"\x1b[C");
            pane.key(b"\r");
            assert!(requests.try_recv().is_err());
            assert_eq!(pane.shows(), ["q"]);
            pane.draw("le\x07");
            assert_eq!(pane.turn(0).size != size, more);
            assert_eq!(pane.shows(), ["r"]);
            pane.key(b"\r");
            let given = answered(requests.try_recv().ok());
            assert_eq!(given, Some(Given::One("1".into())));
        }
    }

    // [queue.first]
    #[test]
    fn a_question_of_another_height_shows_during_a_change_of_login() {
        const LONG: &str = "A much longer answer that leaves no room for another one beside it";
        let mut pane = Pane::new();
        let mut requests = pane.rows.requests().unwrap();
        pane.draw("Building");
        pane.asks("long", [LONG, LONG]);
        let above = usize::from(pane.turn(0).size.rows);
        pane.arrives();
        let client = |pane: &Pane| {
            let rows = pane.terminal.visible_lines();
            assert_eq!(rows[0], "Building");
            assert!(rows[1..above].iter().all(String::is_empty), "{rows:#?}");
        };

        // Somebody answers it in Vapor, and another one comes. The loop would soon give the
        // client its rows, so for a moment nothing flickers.
        pane.asks("short", FOLDERS);
        for later in [0, 200, 99] {
            assert_eq!(pane.switch(later), "");
        }
        assert_ne!(pane.switch(1), "");
        client(&pane);
        assert!(!pane.text().contains(LONG) && pane.text().contains("The archive"));
        assert!(pane.terminal.visible_lines()[23].contains("Later"));
        // All of it is there, so it can have an answer.
        assert_eq!(pane.shows(), ["short"]);
        let (col, row) = pane.rows.find("The archive");
        pane.key(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
        let given = answered(requests.try_recv().ok());
        assert_eq!(given, Some(Given::One("1".into())));

        // Nothing is left of the last one.
        pane.rows.set(Asks::default());
        pane.switch(0);
        client(&pane);
        assert!(
            pane.terminal.visible_lines()[above..]
                .iter()
                .all(String::is_empty)
        );
        assert!(pane.shows().is_empty());
        assert_eq!(pane.turn(0).size, WHOLE);

        // One that needs more rows than there are shows its last ones, and gets no answer before
        // the terminal has all of it.
        pane.asks("short", FOLDERS);
        let above = usize::from(pane.turn(0).size.rows);
        pane.key(b"\x11");
        pane.asks("long", [LONG, LONG]);
        pane.switch(0);
        pane.switch(300);
        let rows = pane.terminal.visible_lines();
        assert_eq!(rows[0], "Building");
        assert!(rows[1..above].iter().all(String::is_empty), "{rows:#?}");
        assert!(rows[23].contains("Later") && !pane.text().contains("The archive"));
        pane.key(b"\r");
        assert!(requests.try_recv().is_err());
        assert_eq!(pane.shows(), ["short"]);
        assert!(usize::from(pane.turn(0).size.rows) < above);
        assert_eq!(pane.shows(), ["long"]);
        pane.key(b"\r");
        assert!(answered(requests.try_recv().ok()).is_some());
    }

    // [screen.guard] [queue.person-answers]
    #[test]
    fn enter_sends_an_answer_once_the_terminal_has_it() {
        // In a low terminal, these words take all the rows until somebody turns to them.
        let need = Need {
            text: "Which one may I remove\nto get more room\non this machine?".into(),
            ..question("q", &FOLDERS)
        };
        for (begun, switches) in [
            ("", false),
            ("\x1b[?2026hhalf a frame", false),
            ("\x1b]0;half a ti", false),
            ("", true),
        ] {
            let mut sent = 0;
            for wait in [30, 90, 270, 330, 900, 3000] {
                let mut pane = Pane::new();
                let mut requests = pane.rows.requests().unwrap();
                pane.resize(9, 60);
                pane.rows.set(Asks {
                    needs: vec![need.clone()],
                    ..Asks::default()
                });
                pane.turn(0);
                pane.arrives();
                assert!(!pane.text().contains("The old builds"), "{}", pane.text());
                pane.draw(begun);
                pane.key(b"\x11");
                for _ in (0..wait).step_by(30) {
                    pane.rows.wait(30);
                    if switches {
                        pane.switch(30);
                    } else {
                        pane.turn(30);
                        pane.arrives();
                    }
                }
                let has = pane.text().contains("The old builds");
                pane.rows.sort(b"\r", false);
                let given = answered(requests.try_recv().ok());
                assert!(given.is_none() || has, "{begun:?} {switches} {wait}");
                sent += u8::from(given.is_some());
            }
            // A frame gets a moment to end. In the other two, the question never has all of its
            // rows.
            let most = match begun {
                "" if !switches => 6,
                "\x1b[?2026hhalf a frame" => 3,
                _ => 0,
            };
            assert_eq!(sent, most, "{begun:?} {switches}");
        }
    }

    // [screen.tap] [queue.person-answers]
    #[test]
    fn a_click_on_rows_that_a_card_has_left_does_nothing() {
        const LONG: &str = "A much longer answer that leaves no room for another one beside it";
        for words in ["", "use the ledger"] {
            let mut pane = Pane::new();
            pane.draw("Building");
            pane.asks("long", [LONG, LONG]);
            pane.turn(0);
            if !words.is_empty() {
                pane.key(b"\x11");
                pane.key(words.as_bytes());
            }
            let above = pane.turn(0).size.rows;
            pane.arrives();
            // During a change of login, the client doesn't get the rows that are left over.
            if words.is_empty() {
                pane.asks("short", FOLDERS);
            } else {
                pane.rows.set(Asks::default());
            }
            pane.switch(0);
            pane.switch(300);
            let (here, was) = (pane.rows.here(), pane.text());
            assert!(was.contains(words) && !was.contains(LONG), "{was}");
            let rows = pane.terminal.visible_lines();
            assert_eq!(rows[usize::from(above)], "", "{was}");
            let row = above + 1;
            pane.key(format!("\x1b[<0;10;{row}M\x1b[<0;10;{row}m").as_bytes());
            pane.switch(0);
            assert_eq!((pane.rows.here(), pane.text()), (here, was.clone()));
            // Nor does a button that goes down or up there.
            let (col, line) = pane
                .rows
                .find(["Ctrl+Q answer", "Esc close"][usize::from(here)]);
            assert!(line > usize::from(row));
            let blank = usize::from(row)..line;
            for (down, up) in blank.flat_map(|blank| [(line, blank), (blank, line)]) {
                pane.key(format!("\x1b[<0;{col};{down}M").as_bytes());
                pane.rows.wait(100);
                pane.rows
                    .sort(format!("\x1b[<0;{col};{up}m").as_bytes(), false);
                pane.switch(0);
                assert_eq!(
                    (pane.rows.here(), pane.text()),
                    (here, was.clone()),
                    "{down} {up}"
                );
            }
        }
    }

    // [screen.guard] [queue.person-answers]
    #[test]
    fn a_click_gives_no_answer_while_the_terminal_has_another_size() {
        for (n, answer) in APART.iter().enumerate() {
            for less in 1..=3 {
                let mut pane = Pane::new();
                let mut requests = pane.rows.requests().unwrap();
                pane.draw(&"line\r\n".repeat(30));
                pane.asks("q", APART);
                pane.turn(0);
                pane.arrives();
                // The window gets a bar of tabs while the login changes.
                pane.resize(WHOLE.rows - less, WHOLE.cols);
                pane.switch(500);
                assert!(pane.shows().is_empty());
                for follows in [false, true] {
                    if follows {
                        pane.turn(500);
                        pane.arrives();
                    }
                    pane.rows.wait(PAUSE);
                    // Until the rows have followed, the terminal is all the client's.
                    assert_eq!(pane.click(answer), !follows);
                    let given = answered(requests.try_recv().ok());
                    assert_eq!(given, follows.then(|| Given::One(n.to_string())));
                }
            }
        }
    }

    // [screen.guard] [queue.person-answers]
    #[test]
    fn enter_gives_no_answer_while_the_terminal_has_another_size() {
        for sizes in [&[23][..], &[20], &[30], &[20, 24], &[30, 24]] {
            for (before, words) in [(true, false), (false, false), (true, true), (false, true)] {
                let mut pane = Pane::new();
                let mut requests = pane.rows.requests().unwrap();
                pane.draw(&"line\r\n".repeat(30));
                pane.asks("q", APART);
                pane.turn(0);
                pane.arrives();
                if before {
                    pane.key(b"\x11");
                    pane.turn(20);
                    pane.arrives();
                }
                // The window gets another size while the login changes.
                for rows in sizes {
                    pane.resize(*rows, WHOLE.cols);
                    pane.switch(20);
                }
                if !before {
                    pane.key(b"\x11");
                    pane.switch(20);
                }
                // Somebody knows what they write, but nobody can tell which answer has the
                // highlight.
                pane.key(if words { b"Both" } else { b"\x1b[B" });
                pane.switch(20);
                pane.key(b"\r");
                let mut given = answered(requests.try_recv().ok());
                let on = format!("{sizes:?} {before} {words}\n{}", pane.text());
                if !words {
                    assert_eq!(given, None, "{on}");
                    // It counts once the terminal has the question again.
                    pane.turn(20);
                    pane.arrives();
                    pane.key(b"\r");
                    given = answered(requests.try_recv().ok());
                }
                let wants = if words { "Both" } else { "1" }.to_owned();
                let wants = if words {
                    Given::Text(wants)
                } else {
                    Given::One(wants)
                };
                assert_eq!(given, Some(wants), "{on}");
            }
        }
    }

    /// tmux takes lines back from its history when it gets more rows. When it gets fewer, what
    /// stands below the cursor goes first.
    #[test]
    fn the_clients_lines_stay_in_a_terminal_that_has_moved_them() {
        for sizes in [&[30, 24, 28][..], &[30, 24], &[20, 24], &[30]] {
            for ends in [false, true] {
                let mut pane = Pane::new();
                let lines: Vec<_> = (1..=60).map(|n| format!("line {n}")).collect();
                pane.draw(&lines.join("\r\n"));
                pane.asks("q", APART);
                // The row with the last one of them.
                let mut last = pane.turn(0).size.rows;
                let mut whole = WHOLE.rows;
                for rows in sizes.iter().copied() {
                    *pane.whole.lock().unwrap() = TermSize { rows, ..WHOLE };
                    pane.switch(20);
                    last = (last + rows.saturating_sub(whole)).min(rows);
                    whole = rows;
                }
                pane.terminal = VtScreen::new(whole.into(), WHOLE.cols.into(), 100);
                let old = "\r\nan old line".repeat((whole - last).into());
                let picture = format!("{}{old}\x1b[{last};8H", lines.join("\r\n"));
                pane.terminal.feed(picture.as_bytes());
                let above = if ends {
                    pane.docked.give_back().unwrap();
                    whole - 1
                } else {
                    pane.turn(20).size.rows
                };
                pane.arrives();
                let at = usize::from(last.min(above));
                let shown = pane.terminal.visible_lines();
                assert_eq!(shown[..at], lines[60 - at..], "{sizes:?} {ends}");
                assert!(!pane.text().contains("an old line"), "{sizes:?} {ends}");
            }
        }
    }

    // [screen.guard] [queue.person-answers]
    #[test]
    fn a_terminal_that_has_its_old_size_again_gets_the_rows_anew() {
        let meanwhile: [&[(u16, u16)]; 13] = [
            &[(5, 80)],
            &[(16, 80)],
            &[(21, 80)],
            &[(23, 80)],
            &[(25, 80)],
            &[(40, 80)],
            &[(24, 60)],
            &[(24, 99)],
            &[(20, 80), (10, 80)],
            &[(10, 80), (40, 80)],
            &[(40, 80), (16, 80)],
            &[(24, 60), (20, 80)],
            &[(5, 80), (24, 80)],
        ];
        let whole = "\x1b[?1049h";
        for (start, last) in [("", 24), (whole, 24), ("", 30), (whole, 30)] {
            for (n, (sizes, moves)) in (0..2).flat_map(|n| {
                let each = meanwhile
                    .iter()
                    .flat_map(|sizes| [(sizes, false), (sizes, true)]);
                each.map(move |each| (n, each))
            }) {
                let on = format!("{start:?} {sizes:?}, then {last}, {moves}");
                let mut pane = Pane::new();
                let mut requests = pane.rows.requests().unwrap();
                pane.draw(&format!("{start}{}", "line\r\n".repeat(30)));
                pane.asks("q", APART);
                pane.turn(0);
                pane.arrives();
                pane.key(b"\x11");
                // The bar of tabs comes and goes while the login changes.
                for (rows, cols) in sizes.iter().copied().chain([(last, WHOLE.cols)]) {
                    pane.resize(rows, cols);
                    pane.switch(500);
                    if moves {
                        // The card is drawn again, where it stood before.
                        pane.key(b"\x1b[B");
                        pane.switch(500);
                    }
                    assert!(pane.shows().is_empty(), "{on}");
                }
                pane.rows.wait(PAUSE);
                if pane.text().contains(APART[n]) {
                    assert!(pane.click(APART[n]), "{on}");
                }
                assert!(requests.try_recv().is_err(), "{on}");

                let fit = pane.turn(500);
                assert!(fit.moved && !pane.turn(20).moved, "{on}");
                pane.arrives();
                assert!(pane.rows.here() && pane.shows() == ["q"], "{on}");
                let text = pane.text();
                for once in ["Question", APART[0], APART[1]] {
                    assert_eq!(text.matches(once).count(), 1, "{on} {text}");
                }
                let above = usize::from(fit.size.rows) - 1;
                pane.draw(&"more\r\n".repeat(above));
                let shown = pane.terminal.visible_lines();
                assert!(
                    shown[..above].iter().all(|row| row == "more"),
                    "{on} {shown:#?}"
                );
                assert!(shown.last().unwrap().contains("Later"), "{on} {shown:#?}");
                // They have moved under whoever is about to click or to press Enter.
                pane.click(APART[n]);
                pane.rows.sort(b"\r", false);
                assert!(requests.try_recv().is_err(), "{on}");
                pane.rows.wait(PAUSE);
                pane.click(APART[n]);
                let given = answered(requests.try_recv().ok());
                assert_eq!(given, Some(Given::One(n.to_string())), "{on}");
            }
        }
    }

    #[test]
    fn the_fewest_rows_and_any_other_width_of_the_terminal_count() {
        for (sizes, counts) in [
            (&[(24, 80)][..], None),
            (&[(30, 80)], Some((30, 80))),
            (&[(30, 80), (24, 80)], Some((24, 80))),
            (&[(10, 80), (40, 80), (24, 80)], Some((10, 80))),
            (&[(40, 80), (24, 60), (24, 80)], Some((24, 60))),
            (&[(20, 60), (10, 80), (30, 80)], Some((10, 60))),
        ] {
            let mut pane = Pane::new();
            pane.asks("q", FOLDERS);
            pane.turn(0);
            for (rows, cols) in sizes.iter().copied() {
                pane.resize(rows, cols);
                pane.switch(500);
            }
            let other = pane.docked.other.map(|size| (size.rows, size.cols));
            assert_eq!(other, counts, "{sizes:?}");
            // The next turn follows the last one, and nothing is left of the others.
            pane.turn(500);
            assert_eq!(pane.docked.other, None, "{sizes:?}");
        }
    }

    /// A change of login can also be the end of the session.
    #[test]
    fn no_line_stays_behind_when_the_session_ends_in_a_terminal_of_another_size() {
        for start in ["", "\x1b[?1049h"] {
            for sizes in [&[5][..], &[16], &[23], &[40], &[23, 24], &[16, 30]] {
                let on = format!("{start:?} {sizes:?}");
                let mut pane = Pane::new();
                pane.draw(&format!("{start}{}", "line\r\n".repeat(30)));
                pane.asks("q", APART);
                pane.turn(0);
                pane.arrives();
                for rows in sizes {
                    pane.resize(*rows, WHOLE.cols);
                    pane.switch(500);
                }
                pane.docked.end().unwrap();
                pane.arrives();
                let shown = pane.terminal.visible_lines();
                let picture = pane.terminal.cursor().0;
                assert!(
                    shown[..picture].iter().all(|row| row == "line"),
                    "{on} {shown:#?}"
                );
                assert!(
                    shown[picture..].iter().all(String::is_empty),
                    "{on} {shown:#?}"
                );
                assert!(picture > 0 || sizes == [5], "{on} {shown:#?}");
            }
        }
    }

    // [queue.next]
    #[test]
    fn the_wait_for_a_forms_next_question_ends_during_a_change_of_login() {
        let mut pane = Pane::new();
        let part = Need {
            text: format!("{}\nWhich folder may I remove?", part_of_form(1, 2)),
            seen: "question-1".into(),
            ..question("part", &FOLDERS)
        };
        pane.rows.set(Asks {
            needs: vec![part],
            ..Asks::default()
        });
        pane.turn(0);
        // It is answered long before the time that it is when the terminal gets the next bytes.
        pane.rows.tick(1);
        pane.key(b"\x11");
        pane.draw("");
        pane.rows.tick(1);
        pane.key(b"\r");
        assert!(pane.rows.here());
        pane.rows.set(Asks::default());
        pane.switch(0);
        assert!(!pane.rows.here());
        pane.switch(300);
        assert_eq!(pane.text().trim_end(), "");
    }

    // [screen.select]
    #[test]
    fn a_copy_goes_to_the_clipboard_between_two_sequences_of_the_client() {
        // "a third one", as the terminal gets it.
        const COPY: &str = "\x1b]52;c;YSB0aGlyZCBvbmU=\x1b\\";
        let mut pane = Pane::new();
        pane.draw("client");
        pane.asks("q", FOLDERS);
        pane.turn(0);
        pane.key(b"\x11");
        pane.draw("");
        pane.key(b"a third one");
        pane.draw("");
        pane.key(b"\x01\x01");
        assert!(!pane.draw("").contains("52;c"));
        pane.draw("\x1b]0;half a ti");
        pane.key(b"\x03");
        assert!(!pane.draw("t").contains("52;c"));
        // It waits for as long as that takes, whatever changes in the rows.
        pane.key(b"!");
        assert!(!pane.draw("l").contains("52;c"));
        // The client's own copies pass as they are, and this one goes out once.
        let own = "\x1b]52;c;b3du\x07";
        let sent = pane.draw(&format!("le\x07{own}"));
        assert_eq!(
            (sent.matches(COPY).count(), sent.matches(own).count()),
            (1, 1)
        );
        assert_eq!(sent.matches("52;c").count(), 2);
        assert!(!pane.draw("more").contains("52;c"));
        assert_eq!(pane.shows(), ["q"]);
    }

    #[test]
    fn the_shell_gets_the_whole_terminal() {
        for last in [
            "done\r\n",
            "\x1b]0;half a title",
            "\x1b[?25l\x1b[12",
            "\x1b7\x1b[2J\x1b]8;;https://a.b\x07a link",
        ] {
            let mut pane = Pane::new();
            pane.draw("client");
            pane.asks("q", FOLDERS);
            pane.turn(0);
            pane.draw(last);
            pane.docked.end().unwrap();
            pane.arrives();
            assert!(pane.shows().is_empty());
            assert!(!pane.text().contains("The archive"), "{last:?}");
            for _ in 0..40 {
                pane.draw("\r\nshell");
            }
            let rows = pane.terminal.visible_lines();
            assert!(rows.iter().all(|row| row == "shell"), "{last:?}: {rows:#?}");
        }
    }

    #[test]
    fn a_failed_upgrade_brings_the_question_back() {
        let mut pane = Pane::new();
        pane.draw("client");
        pane.asks("q", FOLDERS);
        let size = pane.turn(0).size;
        pane.arrives();
        pane.docked.give_back().unwrap();
        pane.arrives();
        assert!(pane.shows().is_empty());
        assert_eq!(pane.text().trim_end(), "client");
        let fit = pane.turn(20);
        pane.arrives();
        assert_eq!((fit.size, fit.moved), (size, false));
        assert!(pane.text().contains("The archive"));
        assert_eq!(pane.shows(), ["q"]);
    }

    #[test]
    fn a_later_copy_knows_which_screen_the_client_is_on() {
        let mut pane = Pane::new();
        let modes = "\x1b[?1049h\x1b[?2004h\x1b[?25l";
        pane.client.feed(modes.as_bytes());
        pane.terminal.feed(modes.as_bytes());
        pane.docked.adopt(modes.as_bytes());
        pane.asks("q", FOLDERS);
        pane.turn(0);
        assert_eq!(pane.arrives().matches("The archive").count(), 1);
        // On the main screen, the rows have to be drawn again.
        assert_eq!(pane.draw("\x1b[?1049l").matches("The archive").count(), 1);
        assert_eq!(pane.shows(), ["q"]);
    }
}
