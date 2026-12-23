// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Where every row and every word goes. The painter and the taps read the same places, so a
//! tap always lands on the word that was drawn there.

use crate::grid::Safe;
use crate::view::{Line, Piece, Stick, Tap, Tone, Which};
use std::ops::Range;
use vapor_proto::home::Client;

/// Beyond this width the eye loses the row on the way to a number at the right.
const WIDEST: u16 = 100;

/// The columns that words use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Margins {
    pub cols: u16,
    /// Where words start. The mark stands two cells before.
    pub left: u16,
    pub width: u16,
}

impl Margins {
    pub fn of(cols: u16) -> Self {
        Self {
            cols,
            left: if cols <= 51 { 2 } else { 3 },
            // A wider pane never has less room than a narrower one.
            width: if cols <= 50 {
                cols.saturating_sub(3)
            } else {
                (cols - 5).clamp(48, WIDEST)
            },
        }
    }

    pub const fn mark(&self) -> u16 {
        self.left - 2
    }
}

/// A piece of a row, at its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub x: u16,
    pub width: u16,
    pub what: What,
    pub tap: Option<Tap>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Words(Safe, Tone),
    Bar { left: u8, pace: Option<u8> },
    Mark(Client),
}

/// One row on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub which: Which,
    pub key: String,
    pub spots: Vec<Spot>,
    /// The column where the row's `left` starts.
    pub start: u16,
    /// The column of the text cursor.
    pub cursor: Option<u16>,
    pub marked: bool,
    pub edge: Option<char>,
    pub tap: Option<Tap>,
    pub asks: bool,
    pub cut: Cut,
}

/// What the edges of the list hide of an item that has room in it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cut {
    /// Rows above are hidden. Scrolled to this row, the list shows the whole item.
    pub above: Option<usize>,
    pub below: bool,
}

/// A frame is its rows, from the top. Rows below the last one are empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub margins: Margins,
    pub rows: Vec<Row>,
    /// The rows with a line at the right edge, which shows where in a longer list these are.
    pub thumb: Range<usize>,
}

impl Frame {
    /// The row with the orange mark: the one with the text cursor, or else the highlight.
    pub fn main(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| r.cursor.is_some())
            .or_else(|| self.rows.iter().position(|r| r.marked))
    }

    /// The row that Enter is about. A search field and what it found can both have the
    /// highlight, and Enter then means what it found.
    pub fn target(&self) -> Option<usize> {
        let on = |r: &Row| r.marked || r.cursor.is_some();
        self.rows.iter().rposition(on)
    }
}

/// Words with one space on each side are the inside of a pill, highlighted or not. The
/// space hangs into the margin, so that the words line up with the rows around them.
fn padded(piece: Option<&Spot>) -> bool {
    matches!(piece.map(|p| &p.what), Some(What::Words(text, _)) if is_pill(text))
}

/// Whether the words have the space around them that a pill needs.
pub(crate) fn is_pill(text: &Safe) -> bool {
    let text = text.as_str();
    text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty()
}

fn spots(pieces: Vec<Piece>) -> Vec<Spot> {
    pieces
        .into_iter()
        .map(|piece| {
            let (what, width, tap) = match piece {
                Piece::Text { text, tone, tap } => {
                    let text = Safe::new(&text);
                    let width = text.width();
                    (What::Words(text, tone), width, tap)
                }
                Piece::Bar { left, cells, pace } => {
                    (What::Bar { left, pace }, usize::from(cells), None)
                }
                Piece::Mark(client) => (What::Mark(client), crate::view::MARK, None),
            };
            Spot {
                x: 0,
                width: u16::try_from(width).unwrap_or(u16::MAX),
                what,
                tap,
            }
        })
        .collect()
}

fn width(spots: &[Spot]) -> usize {
    spots.iter().map(|s| usize::from(s.width)).sum()
}

/// Shortens the pieces to `room` cells, with an ellipsis where something is missing.
fn shorten(spots: &mut Vec<Spot>, room: usize) {
    if width(spots) <= room {
        return;
    }
    let mut used = 0;
    let mut kept = Vec::new();
    for mut spot in spots.drain(..) {
        // One cell stays free for the ellipsis.
        if used + usize::from(spot.width) < room {
            used += usize::from(spot.width);
            kept.push(spot);
            continue;
        }
        let (text, tone) = match &spot.what {
            What::Words(text, tone) => (text.as_str(), *tone),
            What::Bar { .. } | What::Mark(_) => ("", Tone::Dim),
        };
        let text = Safe::new(&format!("{text}…")).cut(room - used);
        spot.width = u16::try_from(text.width()).unwrap_or(0);
        spot.what = What::Words(text, tone);
        if spot.width > 0 {
            kept.push(spot);
        }
        break;
    }
    *spots = kept;
}

fn fit(which: Which, line: Line, margins: Margins) -> Row {
    let mut left = spots(line.left);
    let mut right = spots(line.right);
    let edge = usize::from(margins.left) + usize::from(margins.width);
    let indent = usize::from(line.indent.min(margins.width));
    let start = usize::from(margins.left) + indent - usize::from(padded(left.first()));
    // The first words of the left side matter more than the last ones of the right.
    let least = width(&left).min(8);
    let right_at = loop {
        let end = edge + usize::from(padded(right.last().or(left.last())));
        let Some(first) = right.first() else {
            shorten(&mut left, end.saturating_sub(start));
            break end;
        };
        let gap = if left.is_empty() {
            0
        } else {
            2 - usize::from(padded(Some(first)))
        };
        let blank = matches!(&first.what, What::Words(t, _) if t.as_str().trim().is_empty());
        let at = end.saturating_sub(width(&right));
        if at >= start + least + gap && !(blank && first.tap.is_none()) {
            shorten(&mut left, at - gap - start);
            break at;
        }
        right.remove(0);
    };
    for (side, at) in [(&mut left, start), (&mut right, right_at)] {
        let mut x = at;
        for spot in side {
            spot.x = u16::try_from(x).unwrap_or(u16::MAX);
            x += usize::from(spot.width);
        }
    }
    left.append(&mut right);
    let start = start as u16;
    Row {
        which,
        key: line.key,
        spots: left,
        start,
        cursor: line
            .cursor
            .map(|c| start.saturating_add(c).min(margins.cols.saturating_sub(1))),
        marked: line.marked,
        edge: line.edge,
        tap: line.tap,
        asks: line.asks,
        cut: Cut::default(),
    }
}

/// How far the rows under the prompt are scrolled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scroll {
    /// Rows out of view above the first one.
    pub offset: usize,
    /// The wheel or a tap chose this place. The next key brings the highlight into view.
    pub free: bool,
}

/// What goes on screen, from top to bottom.
#[derive(Debug, Clone, Default)]
pub struct Stack {
    /// The prompt and the choice line. They always stay.
    pub head: Vec<Line>,
    /// The rows under the choice line that belong to the prompt.
    pub board: Vec<Line>,
    pub parts: Vec<(Which, Vec<Line>)>,
    /// One part is open and has the rest of the screen, so its headings stay in place.
    pub open: bool,
}

type Placed = (Which, Line);

pub fn is_blank(line: &Line) -> bool {
    line.left.is_empty()
        && line.right.is_empty()
        && line.edge.is_none()
        && line.cursor.is_none()
        && line.tap.is_none()
        && !line.marked
}

impl Stack {
    pub fn place(self, cols: u16, rows: u16, scroll: &mut Scroll) -> Frame {
        let margins = Margins::of(cols);
        let rows = usize::from(rows);
        let mut top: Vec<Placed> = vec![(Which::Prompt, Line::blank())];
        top.extend(self.head.into_iter().map(|l| (Which::Prompt, l)));
        let trim = |mut lines: Vec<Line>| {
            while lines.last().is_some_and(is_blank) {
                lines.pop();
            }
            lines
        };
        let mut list: Vec<Placed> = Vec::new();
        list.extend(trim(self.board).into_iter().map(|l| (Which::Prompt, l)));
        for (which, lines) in self.parts {
            let lines: Vec<_> = trim(lines).into_iter().skip_while(is_blank).collect();
            if !lines.is_empty() {
                list.push((which, Line::blank()));
                list.extend(lines.into_iter().map(|l| (which, l)));
            }
        }
        // The space under the choice line doesn't scroll away.
        if list.first().is_some_and(|(_, l)| is_blank(l)) {
            top.push((Which::Prompt, list.remove(0).1));
        }

        let narrow = cols <= 50;
        // A short pane that is wide has no use for blank rows. A narrow one needs them for
        // thumbs, and so does an open list, whose groups would run together.
        let least = if narrow || self.open {
            list.len().min(6)
        } else {
            list.len()
        };
        let mut over = (top.len() + least).saturating_sub(rows);
        // Without the space after the board, the next part would read as more of it.
        let ends_board = |rows: &[Placed], i: usize| {
            rows[i].0 != Which::Prompt && i > 0 && rows[i - 1].0 == Which::Prompt
        };
        for (rows, may) in [(&mut list, !narrow && !self.open), (&mut top, true)] {
            while over > 0 && may {
                let spare = |i: &usize| is_blank(&rows[*i].1) && !ends_board(rows, *i);
                let Some(i) = (0..rows.len()).rev().find(spare) else {
                    break;
                };
                rows.remove(i);
                over -= 1;
            }
        }

        // Whatever stands under the prompt, the highlight stays in view.
        let kept = highlight(&list).map_or(0, |_| list.len().min(4));
        top.truncate(rows.saturating_sub(kept).max(rows.min(2)));
        let above = top.len();
        let (list, thumb) = view(list, rows - above, self.open, scroll);
        let whole = top.into_iter().map(|row| (row, Cut::default()));
        let rows = whole.chain(list);
        Frame {
            margins,
            thumb: thumb.start + above..thumb.end + above,
            rows: rows
                .map(|((which, line), cut)| Row {
                    cut,
                    ..fit(which, line, margins)
                })
                .collect(),
        }
    }
}

/// The rows of the list that are in view, and which of them have the line at the edge.
fn view(
    list: Vec<Placed>,
    room: usize,
    open: bool,
    scroll: &mut Scroll,
) -> (Vec<(Placed, Cut)>, Range<usize>) {
    let (top, list): (Vec<_>, Vec<_>) = list
        .into_iter()
        .partition(|(_, l)| open && l.stick == Stick::Top);
    let whole = top.into_iter().map(|row| (row, Cut::default()));
    let mut shown: Vec<_> = whole.take(room).collect();
    let room = room - shown.len();
    let is_heading = |i: usize| open && list[i].1.stick == Stick::Heading;
    if !scroll.free {
        match highlight(&list) {
            Some(mark) => {
                let (first, last) = item(&list, mark);
                let margin = if room >= 10 { 2 } else { 0 };
                let heading = usize::from((0..first).any(is_heading));
                let most = first.saturating_sub(margin + heading);
                let least = (last + 1 + margin).saturating_sub(room);
                let mut at = scroll.offset.max(least).min(most);
                // Start with a whole item, so that no summary stands there without its title.
                while at < most && continues(&list, at + heading) {
                    at += 1;
                }
                // Of an item that is too tall, the row with the highlight matters most.
                scroll.offset = at.max((mark + 1).saturating_sub(room));
            }
            None if open => {}
            None => scroll.offset = 0,
        }
    }
    scroll.offset = scroll.offset.min(list.len().saturating_sub(room));
    let at = scroll.offset;
    // The heading of the rows in view stays. A blank row means that the next one is near.
    let heading = (0..at)
        .rev()
        .find(|i| is_heading(*i))
        .filter(|_| room > 1 && !is_heading(at) && !is_blank(&list[at].1))
        .map(|i| list[i].clone());
    let (start, end) = (at + usize::from(heading.is_some()), at + room);
    let named = (0..list.len()).find(|i| is_heading(*i));
    let cut = |i: usize| {
        let (first, last) = item(&list, i);
        // The name of its group takes the row above it.
        let from = first.saturating_sub(usize::from(named.is_some_and(|name| name < first)));
        let fits = last < from + room;
        Cut {
            above: (fits && first < start).then_some(from),
            below: fits && last >= end,
        }
    };
    let cuts: Vec<_> = (at..end.min(list.len())).map(cut).collect();
    let from = shown.len();
    let hidden = list.len().saturating_sub(room);
    let thumb = if hidden > 0 && room > 0 {
        let long = (room * room / list.len()).max(1);
        let start = from + at * (room - long) / hidden;
        start..start + long
    } else {
        0..0
    };
    shown.extend(list.into_iter().skip(at).zip(cuts));
    if let Some(heading) = heading {
        shown[from] = (heading, Cut::default());
    }
    (shown, thumb)
}

/// This row belongs to the same item as the one above it.
fn continues(list: &[Placed], at: usize) -> bool {
    let key = |i: usize| list.get(i).map(|(which, line)| (which, &line.key));
    key(at).is_some_and(|(_, key)| !key.is_empty()) && at > 0 && key(at) == key(at - 1)
}

/// The row to keep in view: the one with the text cursor, the highlight, or the highlighted
/// model.
fn highlight(list: &[Placed]) -> Option<usize> {
    let on = |l: &Line| {
        l.left
            .iter()
            .any(|p| matches!(p, Piece::Text { tone: Tone::On, .. }))
    };
    list.iter()
        .position(|(_, l)| l.cursor.is_some())
        .or_else(|| list.iter().position(|(_, l)| l.marked))
        .or_else(|| list.iter().position(|(_, l)| on(l)))
}

/// The first and last row of the item that this row belongs to.
fn item(list: &[Placed], at: usize) -> (usize, usize) {
    let first = (0..=at).rev().find(|i| !continues(list, *i));
    let last = (at..list.len()).find(|i| !continues(list, i + 1));
    (first.unwrap_or(at), last.unwrap_or(at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn words(text: &str) -> Piece {
        Piece::new(Tone::Text, text)
    }

    /// The row as it looks on a pane this wide, with `|` at both sides.
    fn drawn(line: Line, cols: u16) -> String {
        let row = fit(Which::Queue, line, Margins::of(cols));
        let mut cells = vec![' '; usize::from(cols)];
        for spot in &row.spots {
            let What::Words(text, _) = &spot.what else {
                continue;
            };
            for (i, c) in text.as_str().chars().enumerate() {
                cells[usize::from(spot.x) + i] = c;
            }
        }
        format!("|{}|", cells.into_iter().collect::<String>())
    }

    #[test]
    fn rows_line_up_with_the_drawings() {
        let choice = || Line::new("", vec![words("Claude  Opus  high")]).right(vec![words("api")]);
        assert_eq!(
            drawn(choice(), 40),
            "|  Claude  Opus  high                api |"
        );
        assert_eq!(
            drawn(choice(), 60),
            "|   Claude  Opus  high                                  api  |"
        );
        let answers = Line::new("", vec![words(" Allow once ")]).right(vec![words(" Open ")]);
        assert_eq!(
            drawn(answers.clone(), 40),
            "|  Allow once                       Open |"
        );
        assert_eq!(
            fit(Which::Queue, answers, Margins::of(40)).spots[0].x,
            1,
            "the padding hangs into the margin"
        );
    }

    #[test]
    fn the_left_side_is_cut_first_and_keeps_its_first_words() {
        let line = |title: &str| {
            Line::new("", vec![words("● "), words(title)]).right(vec![
                words("Sol high"),
                words("    "),
                words("4m"),
            ])
        };
        assert_eq!(
            drawn(line("Rotate the signing keys"), 40),
            "|  ● Rotate the signing…  Sol high    4m |"
        );
        assert_eq!(
            drawn(line("Rotate the signing keys"), 20),
            "|  ● Rotate the…  4m |"
        );
        assert_eq!(drawn(line("Rotate"), 20), "|  ● Rotate       4m |");
    }

    #[test]
    fn a_wider_pane_never_has_less_room() {
        for cols in 1..200 {
            let (a, b) = (Margins::of(cols), Margins::of(cols + 1));
            assert!(a.width <= b.width, "{cols}");
            assert!(a.width == 0 || a.left + a.width < cols + 1, "{cols}");
        }
        assert_eq!(Margins::of(50).width, 47);
        assert_eq!(Margins::of(80).width, 75);
        assert_eq!(Margins::of(200).width, 100);
    }

    fn lines(key: &str, texts: &[&str]) -> Vec<Line> {
        texts
            .iter()
            .map(|t| {
                if t.is_empty() {
                    Line::blank()
                } else {
                    Line::new(key, vec![words(t)])
                }
            })
            .collect()
    }

    fn shown(frame: &Frame) -> Vec<String> {
        frame
            .rows
            .iter()
            .map(|r| {
                r.spots
                    .iter()
                    .map(|s| match &s.what {
                        What::Words(t, _) => t.as_str(),
                        _ => "",
                    })
                    .collect()
            })
            .collect()
    }

    fn busy() -> Stack {
        Stack {
            head: lines("", &["prompt", "", "choice"]),
            board: Vec::new(),
            parts: vec![
                (
                    Which::Queue,
                    lines("n1", &["title", "request", "answers", "", "more"]),
                ),
                (Which::Sessions, Vec::new()),
                (Which::Missions, lines("", &["missions"])),
                (Which::Usage, lines("", &["outlook", "", "one", "two"])),
            ],
            open: false,
        }
    }

    #[test]
    fn a_short_wide_pane_loses_its_blank_rows_from_the_bottom() {
        let rows = |cols, rows| shown(&busy().place(cols, rows, &mut Scroll::default()));
        assert_eq!(
            rows(80, 20),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more", "",
                "missions", "", "outlook", "", "one", "two"
            ]
        );
        assert_eq!(
            rows(80, 14),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more",
                "missions", "outlook", "one", "two"
            ]
        );
        assert_eq!(
            rows(80, 8),
            [
                "prompt", "choice", "title", "request", "answers", "more", "missions", "outlook"
            ]
        );
        // However many blank rows a part ends with, one stands before the next.
        let gap = |ends: &[&str]| {
            let stack = Stack {
                head: lines("", &["prompt"]),
                board: lines("", ends),
                ..busy()
            };
            shown(&stack.place(80, 30, &mut Scroll::default()))[2..6].to_vec()
        };
        assert_eq!(gap(&["Folder", "", ""]), gap(&["Folder"]));
        assert_eq!(gap(&["Folder"]), ["Folder", "", "title", "request"]);
        // That one is the last to go, or the next part would read as more of the board.
        let stack = Stack {
            head: lines("", &["prompt"]),
            board: lines("", &["Folder"]),
            ..busy()
        };
        let short = shown(&stack.place(80, 11, &mut Scroll::default()));
        assert_eq!(short[..4], ["prompt", "Folder", "", "title"]);
        // A narrow pane keeps them for thumbs, and the end runs off the bottom.
        assert_eq!(
            rows(40, 12),
            [
                "", "prompt", "", "choice", "", "title", "request", "answers", "", "more", "",
                "missions"
            ]
        );
    }

    fn sessions() -> Stack {
        let mut rows = lines("", &["count", "search", "", "Vapor"]);
        rows[0].stick = Stick::Top;
        rows[1].stick = Stick::Top;
        rows[3].stick = Stick::Heading;
        for i in 0..6 {
            rows.extend(lines(&format!("v{i}"), &[&format!("v{i}"), "summary"]));
        }
        rows.extend(lines("", &["", "api"]));
        rows.last_mut().unwrap().stick = Stick::Heading;
        for i in 0..6 {
            rows.extend(lines(&format!("a{i}"), &[&format!("a{i}")]));
        }
        Stack {
            head: lines("", &["prompt", "choice"]),
            board: Vec::new(),
            parts: vec![(Which::Sessions, rows)],
            open: true,
        }
    }

    fn mark(stack: &mut Stack, key: &str) {
        let line = stack.parts[0].1.iter_mut().find(|l| l.key == key);
        line.unwrap().marked = true;
    }

    #[test]
    fn a_list_scrolls_under_its_count_and_the_name_of_the_group() {
        let mut scroll = Scroll::default();
        let mut at = |key: &str| {
            let mut stack = sessions();
            mark(&mut stack, key);
            shown(&stack.place(80, 12, &mut scroll)).split_off(4)
        };
        assert_eq!(
            at("v0"),
            [
                "count", "search", "", "Vapor", "v0", "summary", "v1", "summary"
            ]
        );
        // The whole item is in view, and the group's name takes a row of the one above.
        assert_eq!(
            at("v3"),
            [
                "count", "search", "Vapor", "v2", "summary", "v3", "summary", "v4"
            ]
        );
        assert_eq!(
            at("a5"),
            ["count", "search", "api", "a1", "a2", "a3", "a4", "a5"]
        );
        // Up again: it scrolls only as far as it must.
        assert_eq!(
            at("a2"),
            ["count", "search", "api", "a1", "a2", "a3", "a4", "a5"]
        );
        assert_eq!(
            at("a0"),
            ["count", "search", "api", "a0", "a1", "a2", "a3", "a4"]
        );
    }

    #[test]
    fn the_wheel_moves_the_rows_and_the_next_key_brings_the_highlight_back() {
        let mut stack = sessions();
        mark(&mut stack, "v0");
        let mut scroll = Scroll {
            offset: 9,
            free: true,
        };
        let rows = shown(&stack.place(80, 12, &mut scroll));
        assert_eq!(rows[4..8], ["count", "search", "Vapor", "v4"]);
        scroll.free = false;
        let mut stack = sessions();
        mark(&mut stack, "v0");
        let rows = shown(&stack.place(80, 12, &mut scroll));
        assert_eq!(rows[4..8], ["count", "search", "Vapor", "v0"]);
    }

    #[test]
    fn a_row_knows_what_the_edges_hide_of_its_item() {
        let cuts = |offset| {
            let mut scroll = Scroll { offset, free: true };
            let frame = sessions().place(80, 12, &mut scroll);
            let cut = frame.rows.into_iter().filter(|r| r.cut != Cut::default());
            cut.map(|r| (r.key, r.cut.above, r.cut.below))
                .collect::<Vec<_>>()
        };
        // The name of the group stands where the title would be.
        assert_eq!(cuts(10), [("v4".into(), Some(9), false)]);
        assert_eq!(cuts(9), []);
        assert_eq!(cuts(7), [("v5".into(), None, true)]);
    }

    #[test]
    fn a_line_at_the_edge_shows_which_part_of_the_list_is_in_view() {
        let thumb = |rows, offset| {
            let mut scroll = Scroll { offset, free: true };
            sessions().place(80, rows, &mut scroll).thumb
        };
        assert!(thumb(40, 0).is_empty(), "all of it is in view");
        // Six rows stay at the top. Of the other 22, there is room for 14.
        assert_eq!(thumb(20, 0), 6..14);
        assert_eq!(thumb(20, 4), 9..17);
        assert_eq!(thumb(20, 8), 12..20);
    }

    #[test]
    fn a_tall_board_scrolls_to_the_highlighted_model() {
        let mut board = lines(
            "",
            &["Claude", "", "Codex", "", "Neon", "", "Kimi", "", "Mission"],
        );
        board[8].left = vec![Piece::new(Tone::On, " Mission ")];
        let stack = Stack {
            head: lines("", &["prompt", "choice"]),
            board,
            ..busy()
        };
        let rows = shown(&stack.place(40, 9, &mut Scroll::default()));
        assert_eq!(rows[..3], ["", "prompt", "choice"]);
        assert_eq!(rows[8], " Mission ");
    }

    fn any_line() -> impl Strategy<Value = Line> {
        let piece = prop_oneof![
            (r"[ a-z鍵é👩‍🚀\x1b]{0,30}", any::<bool>()).prop_map(|(text, on)| {
                let tone = if on { Tone::On } else { Tone::Text };
                Piece::tap(tone, text, "t")
            }),
            (0_u16..30).prop_map(|cells| Piece::Bar {
                left: 40,
                cells,
                pace: None
            }),
            Just(Piece::Mark(Client::Codex)),
        ];
        let side = proptest::collection::vec(piece, 0..4);
        let stick = prop_oneof![Just(Stick::No), Just(Stick::Top), Just(Stick::Heading)];
        (
            side.clone(),
            side,
            0_u16..90,
            any::<bool>(),
            proptest::option::of(0_u16..90),
            stick,
            "[ab]{0,1}",
        )
            .prop_map(|(left, right, indent, marked, cursor, stick, key)| Line {
                left,
                right,
                indent,
                marked,
                cursor,
                stick,
                key,
                ..Line::default()
            })
    }

    proptest! {
        #[test]
        fn nothing_leaves_the_pane_or_overlaps(
            head in proptest::collection::vec(any_line(), 0..4),
            board in proptest::collection::vec(any_line(), 0..6),
            part in proptest::collection::vec(any_line(), 0..20),
            (cols, rows) in (0_u16..130, 0_u16..30),
            offset in 0_usize..40,
            (open, free) in (any::<bool>(), any::<bool>()),
        ) {
            let stack = Stack { head, board, parts: vec![(Which::Usage, part)], open };
            let mut scroll = Scroll { offset, free };
            let frame = stack.clone().place(cols, rows, &mut scroll);
            if let Some((row, offset)) = frame.rows.iter().find_map(|r| Some((r, r.cut.above?))) {
                // There, all of the item is in view.
                let there = stack.place(cols, rows, &mut Scroll { offset, free: true });
                let whole = |r: &Row| r.key == row.key && r.cut == Cut::default();
                prop_assert!(there.rows.iter().any(whole), "{row:?} {:?}", there.rows);
            }
            prop_assert!(frame.rows.len() <= usize::from(rows));
            prop_assert!(frame.thumb.end <= usize::from(rows));
            let cut = frame.rows.iter().any(|r| r.cut != Cut::default());
            prop_assert!(!(cut && frame.thumb.is_empty()), "{frame:?}");
            for row in &frame.rows {
                let mut free = 0;
                for spot in &row.spots {
                    prop_assert!(spot.x >= free, "{row:?}");
                    free = spot.x + spot.width;
                }
                prop_assert!(free <= cols.max(3), "{free} on {cols}: {row:?}");
                prop_assert!(row.cursor.is_none_or(|c| c < cols.max(1)));
            }
        }
    }
}
