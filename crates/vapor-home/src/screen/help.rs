// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The page behind `?`: every key on one screen.
//!
//! A letter closes the keys and goes to the prompt. Tab opens the models.
//! The issue preview keeps input here until Esc or an explicit open.
//! The arrows and the wheel scroll either page.

use super::Screen;
use crate::fit::Token;
use crate::keys::Input;
use crate::layout::{Frame, Scroll, Stack};
use crate::targets::HOLD;
use crate::view::{Code, Foot, Head, Key, Line, Piece, Stick, Tone, Which};

#[derive(Default)]
pub(super) struct Help {
    keys: Scroll,
    pub(super) preview: Option<Scroll>,
}

fn draft(width: u16, tall: bool) -> Stack {
    let head = Head::about(
        Piece::new(Tone::Title, "?"),
        vec![Token::new(Tone::Name, "Issue preview")],
    )
    .rows(width, tall, true);
    let mut board = Vec::new();
    let mut add = |tone, text: &str| board.extend(Line::flow("issue", tone, text, width.into()));
    add(Tone::Dim, "Edit and post on GitHub. Esc cancels.\n\n");
    add(Tone::Text, &crate::bug::body());
    add(Tone::Dim, "Report security problems privately");
    add(Tone::Text, crate::bug::SECURITY_URL);
    Stack {
        head,
        board,
        open: true,
        tall,
        ..Stack::default()
    }
}

pub(super) fn draft_foot() -> Foot {
    Foot {
        left: vec![Token::new(Tone::Dim, "Esc back").or(1, "Esc").tap("back")],
        right: vec![
            Token::new(Tone::Name, "Enter open GitHub")
                .or(2, "↵ GitHub")
                .tap("open-bug"),
        ],
    }
}

/// A key as a sign and by its name, and what it does.
type Does = (&'static str, &'static str, &'static str);

/// They work in every part.
const EVERYWHERE: &[Does] = &[
    ("↑ ↓", "↑ ↓", "go from row to row"),
    ("← →", "← →", "choose, open, close"),
    ("↵", "Enter", "do what the row says"),
    ("Esc", "Esc", "go one step back"),
    ("^F", "Ctrl+F", "search the sessions"),
    ("^L", "Ctrl+L", "fold or expand list"),
];

/// Where a text can also be spoken. The page has it only on a machine that can listen.
const SPEAK: Does = ("F2", "F2", "speak");

/// They work in one part.
const PARTS: [(Which, &[Does]); 5] = [
    (
        Which::Prompt,
        &[
            ("↵", "Enter", "start a session"),
            ("⇧↵", "Shift+Enter", "begin a new line"),
            ("⇥", "Tab", "model or connection"),
            ("⇧⇥", "Shift+Tab", "raise the effort"),
            ("↑", "↑", "earlier prompts"),
            ("/", "/", "commands"),
            ("@", "@", "names and files"),
            SPEAK,
            ("^S", "Ctrl+S", "save client default"),
            ("^G", "Ctrl+G", "write in your editor"),
            ("^C", "Ctrl+C", "copy, clear, or quit"),
            ("^K", "Ctrl+K", "cut, ^Y puts it back"),
        ],
    ),
    (
        Which::Queue,
        &[
            ("↔↕", "← → ↑ ↓", "choose an answer"),
            ("Pg↕", "PgUp PgDn", "scroll the request"),
            ("L", "L", "decide later"),
            SPEAK,
        ],
    ),
    (
        Which::Sessions,
        &[
            ("/", "/", "find a session"),
            ("F6", "F6", "read replies"),
            ("→", "→", "chapters or next"),
            ("↵", "Enter", "read and reply"),
            ("^P", "Ctrl+P", "links in the reader"),
        ],
    ),
    (Which::Missions, &[("↵", "Enter", "details and actions")]),
    (
        Which::Usage,
        &[
            ("↵", "Enter", "what a login can do"),
            ("F4", "F4", "new session settings"),
        ],
    ),
];

/// Cells for a key's sign, for its name, and for what it does, with the space after each.
const SIGN: usize = 4;
const NAME: usize = 13;
const WORDS: usize = 22;

/// Two keys stand beside each other where their names have room, and where the page would be
/// longer than the pane.
struct Form {
    two: bool,
    names: bool,
}

impl Form {
    fn of(width: usize, room: usize) -> Self {
        // The last words need no space after them.
        let fits = |key: usize, across: usize| (key + WORDS) * across <= width + 2;
        let rows: usize = PARTS.iter().map(|(_, does)| 1 + does.len()).sum();
        let long = EVERYWHERE.len() + rows > room;
        let two = fits(NAME, 2) || long && fits(SIGN, 2);
        Self {
            two,
            names: fits(NAME, 1 + usize::from(two)),
        }
    }

    fn rows(&self, does: &[Does]) -> Vec<Line> {
        let line = |beside: &[Does]| {
            let mut pieces = Vec::new();
            for (nth, (sign, name, does)) in beside.iter().enumerate() {
                let key = match self.names {
                    true => format!("{name:<NAME$}"),
                    false => format!("{sign:<SIGN$}"),
                };
                let words = match nth + 1 == beside.len() {
                    true => (*does).to_owned(),
                    false => format!("{does:<WORDS$}"),
                };
                pieces.extend([Piece::new(Tone::Text, key), Piece::new(Tone::Dim, words)]);
            }
            Line::new("keys", pieces)
        };
        does.chunks(1 + usize::from(self.two)).map(line).collect()
    }
}

fn page(width: u16, rows: u16, tall: bool, hears: bool, restricted: bool) -> Stack {
    let sign = Piece::new(Tone::Title, "?");
    let bug = Token::new(Tone::Dim, "Ctrl+B GitHub bug draft")
        .or(1, "^B GitHub bug")
        .or(2, "")
        .tap("bug");
    let head = Head::about(sign, vec![Token::new(Tone::Name, "Keys")])
        .right(vec![bug])
        .rows(width, tall, true);
    let room = usize::from(rows).saturating_sub(head.len());
    let form = Form::of(width.into(), room);
    let mut lines = form.rows(EVERYWHERE);
    let groups = PARTS.map(|(which, does)| {
        if restricted && matches!(which, Which::Usage | Which::Missions) {
            return Vec::new();
        }
        let mut head = Head::of(which);
        if which == Which::Prompt {
            head = head.left(vec![Token::new(Tone::Name, "Prompt")]);
        }
        let mut lines = head.rows(width, false, false);
        for line in &mut lines {
            // The name of a group stays while its keys scroll by.
            line.stick = Stick::Heading;
        }
        let does = does.iter().copied().filter(|does| hears || *does != SPEAK);
        let does = does.filter_map(|(key, name, action)| {
            if restricted && which == Which::Prompt {
                match name {
                    "Shift+Tab" => return None,
                    "Tab" => return Some((key, name, "choose a connection")),
                    _ => {}
                }
            }
            Some((key, name, action))
        });
        lines.extend(form.rows(&does.collect::<Vec<_>>()));
        lines
    });
    let all = lines.len() + groups.iter().map(|rows| 1 + rows.len()).sum::<usize>();
    for group in groups {
        if group.is_empty() {
            continue;
        }
        if all <= room {
            lines.push(Line::blank());
        }
        lines.extend(group);
    }
    Stack {
        head,
        board: lines,
        open: true,
        tall,
        ..Stack::default()
    }
}

/// How to close the page never gives way.
pub(super) fn foot() -> Foot {
    let letters = Token::new(Tone::Dim, "Any letter goes to the prompt");
    let letters = letters.or(1, "Any letter: the prompt").or(2, "");
    Foot {
        left: vec![letters],
        right: vec![Token::new(Tone::Dim, "Esc close")],
    }
}

impl Screen {
    /// Lays out the page, if it is open.
    pub(super) fn prepare_help(&mut self) -> Option<Frame> {
        let high = self.high();
        let help = self.help.as_mut()?;
        let main = self.columns.main;
        let hears = self.parts[Which::Prompt as usize].hears();
        let mut page = match &mut help.preview {
            Some(scroll) => draft(main.width, self.tall).place_in(main, high, scroll),
            None => {
                use vapor_proto::home::Update;
                let mut keys = page(
                    main.width,
                    high,
                    self.tall,
                    hears,
                    crate::picker::restricted(&self.home),
                );
                let notice = match &self.home.update {
                    Update::Quiet => None,
                    Update::Available { version, command } => {
                        Some(format!("Vapor {version} available\n{command}"))
                    }
                    Update::Installed { version } => Some(format!(
                        "Vapor {version} installed. The service will restart when ready."
                    )),
                };
                if let Some(words) = notice {
                    let width = main.width.saturating_sub(2).into();
                    let lines = Line::flow("update", Tone::Changed, &words, width);
                    keys.board.splice(0..0, lines);
                }
                // [queue.first] Keep counts on demand, off the working screen.
                let counts = self.rex_needs.counts;
                if counts.baseline > 0 || counts.sent > 0 {
                    keys.board.push(Line::blank());
                    let mut metric = |words: String| {
                        keys.board.extend(Line::flow(
                            "attention",
                            Tone::Dim,
                            &words,
                            main.width.saturating_sub(2).into(),
                        ));
                    };
                    metric(format!(
                        "Rex alerts in this window · {} sent · {} without filtering · {} grouped",
                        counts.sent, counts.baseline, counts.grouped
                    ));
                    let away = self.rex_needs.away;
                    if away.baseline > 0 || away.sent > 0 {
                        metric(format!(
                            "While away · {} sent · {} without filtering",
                            away.sent, away.baseline
                        ));
                    }
                    if let Some([(g, grouped), (s, separate)]) =
                        self.rex_needs.waits.summary(self.ms)
                    {
                        metric(format!(
                            "Open at 1 min · {g}/{grouped} grouped questions · {s}/{separate} other routine questions"
                        ));
                    }
                    let [grouped, other] = self.rex_needs.waits.lost;
                    if grouped > 0 || other > 0 {
                        metric(format!(
                            "Timing lost during feed gaps · {grouped} grouped · {other} other"
                        ));
                    }
                }
                keys.place_in(main, high, &mut help.keys)
            }
        };
        page.cols = self.cols;
        Some(std::mem::replace(&mut self.frame, page))
    }

    /// `?` on a row or on an empty prompt. It can also begin a sentence, as any letter can.
    pub(super) fn show_help(&mut self, key: Key, arrived: u64) {
        self.help = Some(Help::default());
        self.letter_acted(None, key, None, arrived);
    }

    /// What the page hid is there again, for the next key or tap to be about.
    pub(super) fn hide_help(&mut self) {
        if self.help.take().is_some() {
            self.stale = true;
            self.prepare();
            self.stale = true;
        }
    }

    /// The page takes what somebody does, or goes away before that does its own work. Says
    /// whether there is nothing left to do.
    pub(super) fn on_help(&mut self, input: &Input, arrived: u64) -> bool {
        let page = self.high().saturating_sub(4).max(1).cast_signed();
        let Some(help) = &mut self.help else {
            return false;
        };
        let tap = match input {
            Input::Tap { col, row } => crate::targets::hit(&self.frame, *col, *row),
            _ => None,
        };
        if let Some(hit) = &tap
            && hit.tap.0 != super::HIDDEN_COUNT
            && self.frame.rows[hit.row].key == crate::controls::PAGES
            && let Some(pages) = self.frame.pages
        {
            if self.targets.settled(hit.row, arrived) {
                pages.go(help.preview.as_mut().unwrap_or(&mut help.keys), &hit.tap.0);
            }
            return true;
        }
        let tap = tap.filter(|hit| self.targets.settled(hit.row, arrived));
        let action = tap.as_ref().map(|hit| hit.tap.0.as_str());
        if help.preview.is_some() {
            if action == Some("back") || *input == Input::Key(Key::plain(Code::Esc)) {
                help.preview = None;
                return true;
            }
            // Only the displayed action can open a URL. Other keys and pastes stay
            // here, even when a request arrives behind the preview.
            let enter = *input == Input::Key(Key::plain(Code::Enter));
            if action == Some("open-bug")
                || (enter
                    && self.frame.rows.iter().enumerate().any(|(i, row)| {
                        row.spots
                            .iter()
                            .any(|s| s.tap.as_ref().is_some_and(|t| t.0 == "open-bug"))
                            && self.targets.settled(i, arrived)
                    }))
            {
                self.close_help(input, arrived);
                self.effects.push(super::Effect::Bug);
                return true;
            }
        }
        let bug = match input {
            Input::Key(key) => {
                *key == (Key {
                    ctrl: true,
                    ..Key::plain(Code::Char('b'))
                })
            }
            Input::Tap { .. } => action == Some("bug"),
            _ => false,
        };
        if bug {
            help.preview.get_or_insert_with(Scroll::default);
            return true;
        }
        let by = match input {
            Input::Point { .. } | Input::Focus(_) => 0,
            Input::Wheel { by, .. } => *by,
            Input::Key(key) if *key == Key::plain(key.code) => match key.code {
                Code::Up => -1,
                Code::Down => 1,
                Code::PageUp => -page,
                Code::PageDown => page,
                _ if help.preview.is_some() => return true,
                _ => return self.close_help(input, arrived),
            },
            _ if help.preview.is_some() => return true,
            _ => return self.close_help(input, arrived),
        };
        let scroll = help.preview.as_mut().unwrap_or(&mut help.keys);
        scroll.offset = scroll.offset.saturating_add_signed(by.into());
        true
    }

    fn close_help(&mut self, input: &Input, arrived: u64) -> bool {
        self.hide_help();
        self.touched = true;
        self.still_until = self.ms + HOLD;
        let key = match input {
            Input::Key(key) => key,
            Input::Tap { .. } => return true,
            _ => return false,
        };
        match key.code {
            Code::Enter => {
                // Held down, it would press what the page hid.
                self.pressed = Some(arrived);
                true
            }
            Code::Esc | Code::Left | Code::Right => true,
            Code::Char('c') => key.ctrl,
            _ => key.letter() == Some('?'),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Columns;
    use crate::fit::line;
    use crate::paint::Canvas;
    use crate::theme::Theme;

    fn drawn(cols: u16, rows: u16, scroll: &mut Scroll) -> (String, bool) {
        let main = Columns::one(cols).main;
        let frame = page(main.width, rows, rows >= 38, true, false).place_in(main, rows, scroll);
        let text = Canvas::new(&frame, rows, &Theme::default()).grid.text();
        (text, frame.thumbs.is_empty())
    }

    // [sessions.search]
    #[test]
    fn the_search_shortcut_works_from_the_prompt_too() {
        for (cols, shortcut) in [(30, "^F"), (80, "Ctrl+F")] {
            let (text, _) = drawn(cols, 25, &mut Scroll::default());
            let row = text
                .lines()
                .find(|row| row.contains("search the sessions"))
                .unwrap();
            assert!(row.contains(shortcut), "{row}");
        }
    }

    #[test]
    fn every_key_is_on_one_screen() {
        for (cols, rows) in [
            (36, 38),
            (54, 22),
            (54, 38),
            (54, 58),
            (80, 22),
            (104, 37),
            (156, 80),
        ] {
            let (text, all) = drawn(cols, rows, &mut Scroll::default());
            assert!(all, "{cols}x{rows}\n{text}");
            assert!(!text.contains('…'), "{cols}x{rows}\n{text}");
            let parts = PARTS.iter().flat_map(|(_, does)| *does);
            for (sign, name, does) in EVERYWHERE.iter().chain(parts) {
                let there = |key| text.contains(&format!("{key} "));
                assert!(there(sign) || there(name), "{cols}x{rows} {name}\n{text}");
                assert!(text.contains(does), "{cols}x{rows} {does}\n{text}");
            }
        }
    }

    #[test]
    fn a_machine_that_cannot_listen_has_no_key_to_speak() {
        let keys = |hears| {
            let lines = page(50, 80, true, hears, false).board;
            lines.iter().filter(|l| l.text().contains("speak")).count()
        };
        assert_eq!((keys(true), keys(false)), (2, 0));
    }

    #[test]
    fn the_last_row_says_in_every_width_how_to_close_the_page() {
        let shown = |width| line(foot().left, foot().right, width).text();
        assert_eq!(shown(52), "Any letter goes to the prompt  Esc close");
        assert_eq!(shown(34), "Any letter: the prompt  Esc close");
        assert_eq!(shown(28).trim_start(), "Esc close");
    }

    #[test]
    fn a_pane_that_is_too_small_shows_the_rest_further_down() {
        let last = PARTS[4].1[0].2;
        for (cols, rows) in [(36, 22), (30, 12), (80, 10), (54, 6)] {
            let mut scroll = Scroll::default();
            let (text, all) = drawn(cols, rows, &mut scroll);
            assert!(!all && !text.contains(last), "{cols}x{rows}\n{text}");
            scroll.offset = 99;
            let (text, _) = drawn(cols, rows, &mut scroll);
            assert!(text.contains(last), "{cols}x{rows}\n{text}");
            assert!(scroll.offset < 99, "it goes no further than the end");
        }
    }
}
