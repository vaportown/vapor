// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Fits the words of a row into its cells. Nothing is ever cut inside a word.
//!
//! Each word brings its shorter forms, and each form has a rank. A row shows the longest forms
//! that fit. As it gets narrower, what has the lowest rank gives way first, and what has the
//! same rank gives way together.
//!
//! ```text
//! let client = Token::new(Tone::Title, "Antigravity").or(20, "Antgrv").or(40, "Agy");
//! let left = Token::new(Tone::Text, "96%").cells(4).gap(" ");
//! let logins = Token::new(Tone::Dim, "2 logins").or(10, "");
//! let speed = Token::new(Tone::Dim, "4%/h").cells(5).or(30, "");
//! Line { key, ..fit::line(vec![client, left, logins], vec![speed], cx.width) }
//! ```
//!
//! [`line`] is for a row by itself. [`table`] is for rows under each other, where a column has
//! one form and one place in all of them. Numbers get the cells of their longest value, so no
//! word moves and none gets shorter when 9% becomes 10%.

use crate::view::{CellWidth, Line, Metadata, Piece, Tap, Tone, cut};

/// One word or number of a row, or a bar, in all of its forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The longest one. Most words have no other, and need no list of them.
    first: Form,
    later: Vec<Form>,
    gap: Option<&'static str>,
    ends: bool,
    optional: bool,
    tap: Option<Tap>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Form {
    rank: u8,
    cells: usize,
    piece: Piece,
    /// It gets the cells that are left over, and it is cut when they are too few.
    title: bool,
}

impl Form {
    fn new(rank: u8, piece: Piece) -> Self {
        Self {
            rank,
            cells: piece.width(),
            piece,
            title: false,
        }
    }
}

impl Token {
    pub fn new(tone: Tone, text: impl Into<String>) -> Self {
        Self::of(Piece::new(tone, text))
    }

    /// Something that isn't a word, such as a bar, or a word that can be clicked.
    pub fn of(mut piece: Piece) -> Self {
        let tap = match &mut piece {
            Piece::Text { tap, .. } => tap.take(),
            _ => None,
        };
        Self {
            first: Form::new(0, piece),
            later: Vec::new(),
            gap: None,
            ends: false,
            optional: false,
            tap,
        }
    }

    /// The host may use the cells of this word for another label once layout finishes.
    #[must_use]
    pub(crate) fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// Holds the place of a word that this row of a table doesn't have.
    pub fn none() -> Self {
        Self::new(Tone::Dim, "")
    }

    /// Words of any length, such as the title of a session. They get the cells that are left
    /// over, and end in `…` when these are too few. Until they have this many cells,
    /// everything else gives way first. What follows them stands after the longest title.
    pub fn title(tone: Tone, text: impl Into<String>, least: usize) -> Self {
        let mut token = Self::new(tone, text);
        (token.first.cells, token.first.title) = (least, true);
        token
    }

    /// The form that it has from this rank on. Without words, it goes away together with the
    /// gap before it.
    #[must_use]
    pub fn or(self, rank: u8, text: impl Into<String>) -> Self {
        let tone = match &self.later.last().unwrap_or(&self.first).piece {
            Piece::Text { tone, .. } => *tone,
            _ => Tone::Dim,
        };
        self.or_piece(rank, Piece::new(tone, text))
    }

    #[must_use]
    pub fn or_piece(mut self, rank: u8, piece: Piece) -> Self {
        debug_assert!(self.later.last().unwrap_or(&self.first).rank < rank);
        self.later.push(Form::new(rank, piece));
        self
    }

    /// The cells that the last form keeps, also while its number needs fewer.
    #[must_use]
    pub fn cells(mut self, cells: usize) -> Self {
        let form = self.later.last_mut().unwrap_or(&mut self.first);
        form.cells = form.cells.max(cells);
        self
    }

    /// What stands between it and the word before it. Without this it is ` · `, and one space
    /// in a table.
    #[must_use]
    pub fn gap(mut self, gap: &'static str) -> Self {
        self.gap = Some(gap);
        self
    }

    /// It stands at the right edge of its column, as numbers do.
    #[must_use]
    pub fn ends(mut self) -> Self {
        self.ends = true;
        self
    }

    #[must_use]
    /// What a tap on it does.
    pub(crate) fn does(&self) -> Option<&Tap> {
        self.tap.as_ref()
    }

    pub fn tap(mut self, tap: impl Into<String>) -> Self {
        self.tap = Some(Tap(tap.into()));
        self
    }

    /// Whether it says what Enter does.
    pub(crate) fn is_enter(&self) -> bool {
        let signs = ["Enter ", "↵ "];
        matches!(&self.first.piece, Piece::Text { text, .. }
            if signs.iter().any(|sign| text.starts_with(sign)))
    }

    /// It goes away from this rank on, if nothing makes it go earlier.
    #[must_use]
    pub(crate) fn until(self, rank: u8) -> Self {
        let last = self.later.last().unwrap_or(&self.first).rank;
        if last < rank { self.or(rank, "") } else { self }
    }

    /// What stands before it when it isn't the first word.
    fn before(&self, table: bool) -> &'static str {
        self.gap.unwrap_or(if table { " " } else { " · " })
    }

    /// While measuring this form, remember the next rank that can change the row.
    fn at(&self, level: u8, next: &mut Option<u8>) -> &Form {
        for form in self.later.iter().rev() {
            if form.rank <= level {
                return form;
            }
            *next = Some(form.rank.min(next.unwrap_or(u8::MAX)));
        }
        &self.first
    }

    /// What the row shows at this level, in at most this many cells.
    fn piece(self, level: u8, cells: usize) -> Piece {
        let mut later = self.later.into_iter().rev();
        let form = later.find(|form| form.rank <= level).unwrap_or(self.first);
        match form.piece {
            Piece::Text { text, tone, .. } => Piece::Text {
                text: if text.width() > cells {
                    cut(&text, cells)
                } else {
                    text
                },
                tone,
                tap: self.tap,
            },
            piece => piece,
        }
    }
}

/// The tokens at the left and at the right end of a row.
type Ends = (Vec<Token>, Vec<Token>);

/// One row of this many cells, from the tokens of its left and its right end.
pub fn line(mut left: Vec<Token>, right: Vec<Token>, width: u16) -> Line {
    // Hundreds of sessions have one text of any length in their second row, and nothing beside
    // it that could give way.
    if let ([token], []) = (&*left, &*right)
        && token.first.title
        && token.later.is_empty()
    {
        let cells = token.first.cells.max(usize::from(width));
        let piece = left.pop().map(|token| token.piece(0, cells));
        let piece = piece.filter(|piece| piece.width() > 0);
        return Line::new("", piece.into_iter().collect());
    }
    let mut lines = fit(vec![(left, right)], width, false);
    lines.pop().unwrap_or_default()
}

/// Rows under each other. The nth tokens of all rows are one column.
pub fn table(rows: Vec<Ends>, width: u16) -> Vec<Line> {
    fit(rows, width, true)
}

fn fit(rows: Vec<Ends>, width: u16, table: bool) -> Vec<Line> {
    let width = usize::from(width);
    let mut level = 0;
    let (mut left, mut right, cells) = loop {
        let mut next = None;
        let left = End::of(&rows, false, level, table, &mut next);
        let right = End::of(&rows, true, level, table, &mut next);
        // The loop wants two cells between the two ends. Without them it drops words.
        let gap = 2 * usize::from(left.cells > 0 && right.cells > 0);
        let cells = left.cells + gap + right.cells;
        if cells <= width {
            break (left, right, cells);
        }
        let Some(next) = next else {
            break (left, right, cells);
        };
        level = next;
    };
    let mut spare = width.saturating_sub(cells);
    for column in left.columns.iter_mut().chain(&mut right.columns) {
        let more = column.title.saturating_sub(column.cells).min(spare);
        column.cells += more;
        spare -= more;
    }
    let lines = rows.into_iter().map(|row| {
        let (start, _, _) = left.pieces(row.0, level, table);
        let (mut end, blank, metadata) = right.pieces(row.1, level, table);
        // The loop puts the end of these words at the edge, so what is empty there counts.
        if blank > 0 && !end.is_empty() {
            end.push(space(blank));
        }
        Line {
            metadata,
            ..Line::new("", start).right(end)
        }
    });
    lines.collect()
}

fn space(cells: usize) -> Piece {
    Piece::new(Tone::Dim, " ".repeat(cells))
}

/// The columns at the left or the right end of the rows, at one level.
struct End {
    columns: Vec<Column>,
    cells: usize,
}

struct Column {
    /// The space before it. The first one that shows has none.
    gap: usize,
    cells: usize,
    title: usize,
}

impl End {
    fn of(rows: &[Ends], right: bool, level: u8, table: bool, next: &mut Option<u8>) -> Self {
        let rows = rows.iter().map(|row| {
            if right {
                row.1.as_slice()
            } else {
                row.0.as_slice()
            }
        });
        let count = rows.clone().map(<[Token]>::len).max().unwrap_or(0);
        let mut end = Self {
            columns: Vec::with_capacity(count),
            cells: 0,
        };
        for nth in 0..count {
            let mut column = Column {
                gap: 0,
                cells: 0,
                title: 0,
            };
            for token in rows.clone().filter_map(|row| row.get(nth)) {
                let form = token.at(level, next);
                let gap = token
                    .gap
                    .map_or(if table { 1 } else { 3 }, CellWidth::width);
                column.gap = column.gap.max(gap);
                column.cells = column.cells.max(form.cells);
                if form.title {
                    column.title = column.title.max(form.piece.width());
                }
            }
            if end.cells == 0 || column.cells == 0 {
                column.gap = 0;
            }
            end.cells += column.gap + column.cells;
            end.columns.push(column);
        }
        end
    }

    /// The words of one row, and the empty cells after the last one. In a table, spaces put
    /// each word at the place of its column.
    fn pieces(&self, tokens: Vec<Token>, level: u8, table: bool) -> (Vec<Piece>, usize, Metadata) {
        let mut metadata = Metadata::Fixed;
        // Each word can have a space before it.
        let mut pieces = Vec::with_capacity(2 * tokens.len());
        let mut tokens = tokens.into_iter();
        let mut blank = 0;
        for column in &self.columns {
            // A row can end before the last column. Then it has nothing to show there.
            let Some(token) = tokens.next() else {
                blank += if table { column.gap + column.cells } else { 0 };
                continue;
            };
            let (before, ends) = (token.before(table), token.ends);
            let optional = token.optional;
            let piece = token.piece(level, column.cells);
            let width = piece.width();
            let mut rest = 0;
            if table {
                rest = column.cells.saturating_sub(width);
                blank += column.gap;
            } else if width > 0 && !pieces.is_empty() {
                pieces.push(Piece::new(Tone::Dim, before));
            }
            if ends {
                blank += std::mem::take(&mut rest);
            }
            if width > 0 {
                if blank > 0 {
                    pieces.push(space(std::mem::take(&mut blank)));
                }
                if optional {
                    metadata = Metadata::Word(pieces.len());
                }
                pieces.push(piece);
            } else if optional {
                metadata = Metadata::Gap;
            }
            blank += rest;
        }
        (pieces, blank, metadata)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::collection::{btree_map, vec};
    use proptest::prelude::*;

    /// A heading of the usage panel.
    fn heading(left: &str, width: u16) -> String {
        let client = Token::new(Tone::Title, "Antigravity")
            .or(20, "Antgrv")
            .or(40, "Agy");
        let left = Token::new(Tone::Text, left).cells(4).gap(" ");
        let logins = Token::new(Tone::Dim, "2 logins").or(10, "");
        let speed = Token::new(Tone::Dim, "4%/h").cells(5).or(30, "");
        line(vec![client, left, logins], vec![speed], width).text()
    }

    #[test]
    fn what_has_the_lowest_rank_gives_way_first() {
        assert_eq!(heading("96%", 34), "Antigravity 96% · 2 logins  4%/h");
        assert_eq!(heading("96%", 33), "Antigravity 96%  4%/h");
        assert_eq!(heading("96%", 23), "Antigravity 96%  4%/h");
        assert_eq!(heading("96%", 22), "Antgrv 96%  4%/h");
        assert_eq!(heading("96%", 17), "Antgrv 96%");
        assert_eq!(heading("96%", 10), "Agy 96%");
    }

    #[test]
    fn no_word_gets_shorter_when_a_number_gets_longer() {
        for width in 8..40 {
            let short = heading("9%", width).replace("9%", "100%");
            assert_eq!(short, heading("100%", width), "{width}");
        }
    }

    #[test]
    fn what_has_the_same_rank_gives_way_together() {
        let shown = |width| {
            let client = |name, short| Token::new(Tone::Dim, name).or(1, short);
            let when = |text| Token::new(Tone::Text, text).gap(" ");
            let words = vec![
                client("Claude", "Cld"),
                when("11pm"),
                client("Codex", "Cdx"),
                when("Thu"),
            ];
            line(words, Vec::new(), width).text()
        };
        assert_eq!(shown(23), "Claude 11pm · Codex Thu");
        // It misses one cell, which one short name would save.
        assert_eq!(shown(22), "Cld 11pm · Cdx Thu");
    }

    #[test]
    fn a_column_has_one_form_and_one_place() {
        let row = |code: &str, left: &str, reset: [&str; 2], note: &str| {
            let left = vec![
                Token::new(Tone::Title, code),
                Token::new(Tone::Text, left).cells(4).ends(),
                Token::new(Tone::Dim, reset[0]).or(10, reset[1]),
            ];
            let note = Token::new(Tone::Dim, note).cells(9).ends().or(20, "");
            (left, vec![note])
        };
        let rows = vec![
            row("ann", "32%", ["Mon 11pm", "M11p"], "12%/h (4)"),
            row("bob", "100%", ["Sat 6:42pm", "Sa7p"], "ready"),
        ];
        let shown = |width| {
            let lines = table(rows.clone(), width).into_iter();
            lines.map(|line| line.text()).collect::<Vec<_>>()
        };
        let wide = [
            "ann  32% Mon 11pm  12%/h (4)",
            "bob 100% Sat 6:42pm      ready",
        ];
        assert_eq!(shown(30), wide);
        let short = ["ann  32% M11p  12%/h (4)", "bob 100% Sa7p      ready"];
        assert_eq!(shown(29), short);
        assert_eq!(shown(23), ["ann  32% M11p", "bob 100% Sa7p"]);
    }

    #[test]
    fn a_title_gets_what_is_left_over() {
        let shown = |width| {
            let title = Token::title(Tone::Title, "Rotate the signing keys", 10);
            let login = Token::new(Tone::Dim, "Claude ann").or(5, "ann");
            line(vec![title], vec![login], width).text()
        };
        assert_eq!(shown(40), "Rotate the signing keys  Claude ann");
        assert_eq!(shown(30), "Rotate the signin…  Claude ann");
        assert_eq!(shown(22), "Rotate th…  Claude ann");
        assert_eq!(shown(21), "Rotate the sign…  ann");
    }

    #[test]
    fn what_follows_a_title_stands_after_the_longest_one() {
        let shown = |width| {
            let row = |title: &str, folder| {
                let title = Token::title(Tone::Title, title, 6);
                let left = vec![title, Token::new(Tone::Dim, folder)];
                (left, vec![Token::new(Tone::Dim, "Sat 11a")])
            };
            let rows = vec![row("Move the docs", "web"), row("Trim", "api")];
            let lines = table(rows, width).into_iter();
            lines.map(|line| line.text()).collect::<Vec<_>>()
        };
        let whole = ["Move the docs web  Sat 11a", "Trim          api  Sat 11a"];
        assert_eq!(shown(60), whole);
        assert_eq!(shown(26), whole);
        assert_eq!(shown(20), ["Move t… web  Sat 11a", "Trim    api  Sat 11a"]);
    }

    #[test]
    fn a_title_alone_keeps_the_same_text_and_tap_as_the_general_layout() {
        for text in ["", "鍵", "A short note", "e\u{301} 界"] {
            for least in [0, 2, 8] {
                let words = vec![Token::title(Tone::Title, text, least).tap("open")];
                for width in 0..=16 {
                    let expected = fit(vec![(words.clone(), Vec::new())], width, false);
                    assert_eq!(line(words.clone(), Vec::new(), width), expected[0]);
                }
            }
        }
    }

    #[test]
    fn a_shorter_form_on_either_side_can_choose_the_next_rank() {
        let shown = |width| {
            let name = Token::new(Tone::Title, "abc").or(8, "ab").or(255, "a");
            let time = Token::new(Tone::Dim, "xyz").or(3, "xy").or(14, "x");
            line(vec![name], vec![time], width).text()
        };
        assert_eq!(shown(8), "abc  xyz");
        assert_eq!(shown(7), "abc  xy");
        assert_eq!(shown(6), "ab  xy");
        assert_eq!(shown(5), "ab  x");
        assert_eq!(shown(4), "a  x");
        assert_eq!(shown(0), "a  x");
    }

    #[test]
    fn titles_share_spare_cells_from_the_left_at_the_chosen_rank() {
        let shown = |width| {
            let title = Token::title(Tone::Title, "鍵abc", 2).or(5, "x");
            let note = Token::new(Tone::Dim, "n").gap("界");
            let right = Token::title(Tone::Title, "12345", 2);
            line(vec![title, note], vec![right], width).text()
        };
        assert_eq!(shown(15), "鍵abc界n  12345");
        assert_eq!(shown(13), "鍵abc界n  12…");
        assert_eq!(shown(11), "鍵a…界n  1…");
        assert_eq!(shown(8), "x界n  1…");
        assert_eq!(shown(0), "x界n  1…");
    }

    #[test]
    fn a_word_keeps_what_a_click_on_it_does() {
        let word = Token::of(Piece::tap(Tone::Text, "2 done", "done")).or(5, "2");
        for width in [6, 1] {
            let line = line(vec![word.clone()], Vec::new(), width);
            let tap = line.left.iter().find_map(|piece| match piece {
                Piece::Text { tap, .. } => tap.clone(),
                _ => None,
            });
            assert_eq!(tap, Some(Tap("done".into())));
        }
    }

    /// The forms of a column, from the longest to the shortest: the rank and the cells.
    type Forms = Vec<(u8, usize)>;

    fn a_column() -> impl Strategy<Value = (Forms, bool)> {
        let later = btree_map(1_u8..40, prop_oneof![Just(0), 2_usize..12], 0..4);
        (2_usize..16, later, any::<bool>()).prop_map(|(first, later, ends)| {
            let mut cells: Vec<_> = later.values().copied().chain([first]).collect();
            cells.sort_unstable_by(|a, b| b.cmp(a));
            let ranks = std::iter::once(0).chain(later.into_keys());
            (ranks.zip(cells).collect(), ends)
        })
    }

    /// Its word begins with the letter of the column and the number of the form. It needs at
    /// most this many of the cells.
    fn a_token(nth: usize, (forms, ends): &(Forms, bool), needs: usize) -> Token {
        let word = |form: usize, cells: usize| match cells {
            0 => String::new(),
            _ => {
                let rest = "x".repeat(needs.min(cells).saturating_sub(2));
                format!("{}{form}{rest}", char::from(b'a' + nth as u8))
            }
        };
        let mut token = Token::new(Tone::Text, word(0, forms[0].1)).cells(forms[0].1);
        for (form, (rank, cells)) in forms.iter().enumerate().skip(1) {
            token = token.or(*rank, word(form, *cells)).cells(*cells);
        }
        if *ends { token.ends() } else { token }
    }

    /// The column, the form, and the first and last cell of each word.
    fn places(line: &Line, room: usize) -> Vec<(usize, usize, [usize; 2])> {
        let width = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
        let right = room.saturating_sub(width(&line.right));
        let mut places = Vec::new();
        for (pieces, mut x) in [(&line.left, 0), (&line.right, right)] {
            for piece in pieces {
                let end = x + piece.width();
                if let Piece::Text { text, .. } = piece
                    && let [column @ b'a'..=b'z', form, ..] = text.as_bytes()
                {
                    let (column, form) = (column - b'a', form - b'0');
                    places.push((column.into(), form.into(), [x, end]));
                }
                x = end;
            }
        }
        places
    }

    proptest! {
        /// One title alone takes a shorter way, which must show the same.
        #[test]
        fn a_title_alone_looks_as_it_does_among_others(
            text in r"[a-z 鍵é👩‍🚀]{0,40}",
            least in 0usize..30,
            width in 0u16..50,
        ) {
            let left = vec![Token::title(Tone::Dim, text, least).tap("open a")];
            let mut others = fit(vec![(left.clone(), Vec::new())], width, false);
            prop_assert_eq!(Some(line(left, Vec::new(), width)), others.pop());
        }

        #[test]
        fn columns_never_move_and_a_wider_table_never_has_shorter_words(
            columns in vec(a_column(), 1..9),
            split in 0_usize..9,
            needs in vec(vec(0_usize..16, 9), 1..6),
            width in 20_u16..200,
            more in 1_u16..200,
        ) {
            let split = split.min(columns.len());
            let row = |needs: &Vec<usize>| {
                let tokens = columns.iter().zip(needs).enumerate();
                let tokens = tokens.map(|(nth, (column, needs))| a_token(nth, column, *needs));
                let mut left: Vec<_> = tokens.collect();
                let right = left.split_off(split);
                (left, right)
            };
            let rows: Vec<_> = needs.iter().map(row).collect();
            let shown = |width: u16| -> Vec<_> {
                let lines = table(rows.clone(), width);
                lines.iter().map(|line| places(line, width.into())).collect()
            };
            let (narrow, wide) = (shown(width), shown(width + more));
            for row in &narrow {
                prop_assert_eq!(row.len(), narrow[0].len());
                for ((column, form, cells), first) in row.iter().zip(&narrow[0]) {
                    prop_assert_eq!((column, form), (&first.0, &first.1));
                    // Numbers are in line at their last digit, and words at their first letter.
                    let edge = usize::from(columns[*column].1);
                    prop_assert_eq!(cells[edge], first.2[edge]);
                }
            }
            for (column, form, _) in &narrow[0] {
                let wider = wide[0].iter().find(|word| word.0 == *column);
                prop_assert!(wider.is_some_and(|word| word.1 <= *form));
            }
            // It never needs more cells than there are, unless every word is as short as it can be.
            let shortest =
                |(column, form, _): &(usize, usize, _)| columns[*column].0.len() == form + 1;
            let edge = usize::from(width) + 2;
            for row in &narrow {
                let (left, right) = row.split_at(row.partition_point(|word| word.0 < split));
                let end = left.last().map_or(0, |(.., cells)| cells[1] + 2);
                let start = right.first().map_or(edge, |(.., cells)| cells[0]);
                prop_assert!(end <= start || row.iter().all(shortest), "{:?} in {}", row, width);
            }
        }

        #[test]
        fn a_title_never_makes_its_row_too_wide(
            title in "[a-z 鍵]{0,60}",
            width in 20_u16..100,
        ) {
            let speed = Token::new(Tone::Dim, "12%/h").or(1, "");
            let words = Token::title(Tone::Title, &title, 12);
            let row = line(vec![words], vec![speed], width);
            let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
            prop_assert!(cells(&row.left) + 2 + cells(&row.right) <= usize::from(width));
            let text = row.text();
            prop_assert!(text.starts_with(&title) || text.contains('…'), "{}", text);
        }
    }
}
