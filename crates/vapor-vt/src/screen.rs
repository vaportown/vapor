#![allow(unexpected_cfgs)]
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::collections::VecDeque;

use crate::osc7501::{StatusFrame, parse_osc_7501_payload};
use crate::rows::one_column;

const MAX_CSI_PARAMS: usize = 16;

/// Hard cap on bytes buffered for a single OSC payload. A well-formed `OSC 7501` report is
/// at most a few kilobytes (its `msg` is capped at 2048 characters before base64); anything
/// longer is discarded without growing memory.
const MAX_OSC_CAPTURE: usize = 4096;

/// Hard cap on decoded status frames waiting to be drained by the caller.
const MAX_PENDING_STATUS_FRAMES: usize = 16;

const OSC_STATUS_PREFIX: &[u8] = b"7501;";

/// A change to the terminal's program status records, including shell lifecycle events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalStatusEvent {
    Frame(StatusFrame),
    ShellPrompt,
    FullReset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    StringIgnoreEsc,
    Escape,
    Csi,
    Osc,
    OscEsc,
    StringIgnore,
    CharsetDesignate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CsiAccumulator {
    params: [u16; MAX_CSI_PARAMS],
    param_count: usize,
    has_param: bool,
    current_param: u16,
    private_prefix: Option<u8>,
}

impl CsiAccumulator {
    const fn new() -> Self {
        Self {
            params: [0; MAX_CSI_PARAMS],
            param_count: 0,
            current_param: 0,
            has_param: false,
            private_prefix: None,
        }
    }

    fn reset(&mut self) {
        self.param_count = 0;
        self.current_param = 0;
        self.has_param = false;
        self.private_prefix = None;
    }

    fn push_digit(&mut self, digit: u8) {
        self.current_param = self
            .current_param
            .saturating_mul(10)
            .saturating_add(u16::from(digit));
        self.has_param = true;
    }

    fn push_separator(&mut self) {
        if self.param_count < MAX_CSI_PARAMS {
            self.params[self.param_count] = if self.has_param {
                self.current_param
            } else {
                0
            };
            self.param_count += 1;
        }
        self.current_param = 0;
        self.has_param = false;
    }

    fn finish(&mut self) {
        if (self.has_param || self.param_count > 0) && self.param_count < MAX_CSI_PARAMS {
            self.params[self.param_count] = if self.has_param {
                self.current_param
            } else {
                0
            };
            self.param_count += 1;
        }
    }

    fn param(&self, index: usize) -> u16 {
        if index < self.param_count {
            self.params[index]
        } else {
            0
        }
    }
}

/// What `ESC 7` keeps for `ESC 8`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SavedCursor {
    row: usize,
    col: usize,
    wrap_pending: bool,
    dim: bool,
}

/// What a row's cells don't say. Erasing the whole row, or scrolling it away, starts it anew.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RowState {
    /// It can still contain part of a menu from a different size.
    stale: bool,
    /// It has or had a character that takes two columns or none on a terminal. Here each one
    /// takes one cell, so what the program drew after it can be in another place there.
    uneven: bool,
    /// The columns from the first up to the second hold no letter that isn't in dim ink. Letters
    /// elsewhere can be dim, too: only the last such part of a row is known.
    dim: (usize, usize),
}

impl RowState {
    /// Notes the ink of the letter that comes to `col`, and says whether a dim one stood there.
    fn ink(&mut self, row: &[char], col: usize, dim: bool) -> bool {
        let (start, end) = self.dim;
        let was = start <= col && col < end;
        if dim {
            // Blank cells have no ink, so the part reaches over those before the letter.
            let joins = start <= col && (col <= end || row[end..col].iter().all(|&c| c == ' '));
            self.dim = (
                if joins { start } else { col },
                (col + 1).max(if joins { end } else { 0 }),
            );
        } else if was {
            self.dim = if col > start {
                (start, col)
            } else {
                (col + 1, end)
            };
        }
        if self.dim.0 >= self.dim.1 {
            self.dim = (0, 0);
        }
        was
    }
}

/// The one of a terminal's two screens that isn't shown now.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HiddenScreen {
    grid: Vec<Vec<char>>,
    states: Vec<RowState>,
    saved: SavedCursor,
    /// Its rows were cut or padded to a new width, and nothing was drawn for that one.
    undrawn: bool,
}

/// Bounded 2D VT screen with hard scrollback memory cap and chunk-invariant streaming parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtScreen {
    rows: usize,
    cols: usize,
    max_scrollback: usize,
    grid: Vec<Vec<char>>,
    scrollback: VecDeque<Vec<char>>,
    cursor_row: usize,
    cursor_col: usize,
    /// Controls that move the cursor or the rows and that this model doesn't know.
    unread_moves: u64,
    wrap_pending: bool,
    saved: SavedCursor,
    /// The first and the last row that scrolling moves (`CSI top ; bottom r`).
    margins: (usize, usize),
    /// Whether a row that is full goes on in the next one (mode 7).
    wraps: bool,
    /// Whether a new character moves the rest of its row to the right (mode 4).
    inserts: bool,
    /// Whether letters are drawn in dim ink now.
    dim: bool,
    /// The main screen while `alternate`, and the alternate one otherwise. A program that
    /// draws the whole screen uses the alternate one, and the shell's rows come back after it.
    hidden: Option<Box<HiddenScreen>>,
    alternate: bool,
    state: ParserState,
    csi: CsiAccumulator,
    utf8_buf: [u8; 4],
    utf8_len: u8,
    utf8_expected: u8,
    osc_buf: Vec<u8>,
    osc_overflow: bool,
    status_frames: VecDeque<StatusFrame>,
    /// The last displayed grid when the child began a synchronized update.
    synchronized_since: Option<u64>,
    /// The screen epoch right after the last change of width, until something is drawn.
    resize_epoch: Option<u64>,
    states: Vec<RowState>,
    /// The character drawn last, which a program can ask for again.
    last_char: Option<char>,
    /// Monotonically incremented whenever the visible screen changes.
    pub screen_epoch: u64,
}

impl VtScreen {
    /// Creates a new bounded `VtScreen`.
    ///
    /// `rows` and `cols` are clamped to at least `1` so cursor coordinates are always in-bounds.
    #[must_use]
    pub fn new(rows: usize, cols: usize, max_scrollback: usize) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let grid = vec![vec![' '; cols]; rows];
        Self {
            rows,
            cols,
            max_scrollback,
            grid,
            scrollback: VecDeque::with_capacity(max_scrollback.min(64)),
            cursor_row: 0,
            cursor_col: 0,
            unread_moves: 0,
            wrap_pending: false,
            saved: SavedCursor::default(),
            margins: (0, rows - 1),
            wraps: true,
            inserts: false,
            dim: false,
            hidden: None,
            alternate: false,
            state: ParserState::Ground,
            csi: CsiAccumulator::new(),
            utf8_buf: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            osc_buf: Vec::new(),
            osc_overflow: false,
            status_frames: VecDeque::new(),
            synchronized_since: None,
            resize_epoch: None,
            states: vec![RowState::default(); rows],
            last_char: None,
            screen_epoch: 0,
        }
    }

    /// Removes and returns the `OSC 7501` status frames decoded since the last call, oldest
    /// first. At most `MAX_PENDING_STATUS_FRAMES` are retained between calls.
    pub fn take_status_frames(&mut self) -> Vec<StatusFrame> {
        self.status_frames.drain(..).collect()
    }

    /// Resizes the visible grid to `rows` x `cols` (each clamped to at least `1`).
    ///
    /// Columns are truncated or padded on the right. When rows shrink, blank rows below the
    /// cursor are dropped first and the remainder scrolls off the top into scrollback, so the
    /// most recent output stays visible, matching what a terminal shows after `SIGWINCH`.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if rows == self.rows && cols == self.cols {
            return;
        }
        // A new width cuts or pads the rows the child drew for the old one. A new height
        // alone keeps every row whole, and leaves rows that were already cut unread.
        let new_width = cols != self.cols;
        let undrawn = new_width || !self.drawn_since_resize();

        if new_width {
            for row in &mut self.grid {
                row.resize(cols, ' ');
            }
            self.cols = cols;
        }

        while self.grid.len() > rows {
            let last = self.grid.len() - 1;
            let last_is_blank = self.grid[last].iter().all(|&c| c == ' ');
            if last_is_blank && self.cursor_row < last {
                self.grid.pop();
                self.states.pop();
            } else {
                let scrolled = self.grid.remove(0);
                self.states.remove(0);
                self.push_scrollback(scrolled);
                self.cursor_row = self.cursor_row.saturating_sub(1);
            }
        }
        while self.grid.len() < rows {
            self.grid.push(vec![' '; cols]);
        }
        self.rows = rows;
        self.states.resize(rows, RowState::default());
        self.margins = (0, rows - 1);
        if let Some(hidden) = &mut self.hidden {
            for row in &mut hidden.grid {
                row.resize(cols, ' ');
            }
            hidden.grid.resize(rows, vec![' '; cols]);
            hidden.states.resize(rows, RowState::default());
            hidden.states.iter_mut().for_each(|row| row.stale = true);
            hidden.undrawn |= new_width;
        }
        self.states.iter_mut().for_each(|row| row.stale = true);

        self.cursor_row = self.cursor_row.min(self.rows - 1);
        self.cursor_col = self.cursor_col.min(self.cols - 1);
        self.wrap_pending = false;
        self.bump_epoch();
        if undrawn {
            self.resize_epoch = Some(self.screen_epoch);
        }
    }

    /// How many controls came that move or erase something and that this model doesn't know.
    /// From the first one on, the grid can be wrong.
    #[must_use]
    pub const fn unread_moves(&self) -> u64 {
        self.unread_moves
    }

    /// Whether the child has changed the visible screen since the terminal's width last
    /// changed. Until it has, the grid holds rows cut or padded to the new width, not rows
    /// the child drew for it.
    #[must_use]
    pub fn drawn_since_resize(&self) -> bool {
        self.resize_epoch != Some(self.screen_epoch)
    }

    /// How many rows, from the top, reach to the last one that can still contain part of a
    /// menu from a different size.
    pub(crate) fn stale_rows(&self) -> usize {
        let last = self.states.iter().rposition(|row| row.stale);
        last.map_or(0, |last| last + 1)
    }

    /// How many of the first `rows` rows reach to the last one whose text can differ from what
    /// a terminal shows.
    pub(crate) fn uneven_rows(&self, rows: usize) -> usize {
        let last = self.states.iter().take(rows).rposition(|row| row.uneven);
        last.map_or(0, |last| last + 1)
    }

    /// Whether every letter of a row from `col` on is in dim ink. A row without one has none.
    pub(crate) fn dim_from(&self, row: usize, col: usize) -> bool {
        let (start, end) = self.states[row].dim;
        let mut letters = (col..self.cols).filter(|&at| self.grid[row][at] != ' ');
        letters
            .next()
            .is_some_and(|first| start <= first && first < end)
            && letters.next_back().is_none_or(|last| last < end)
    }

    /// The screen epoch at the start of the current synchronized update (DEC
    /// private mode 2026). The grid can change before the terminal shows it.
    #[must_use]
    pub const fn synchronized_since(&self) -> Option<u64> {
        self.synchronized_since
    }

    /// Whether the bytes fed so far end between frames: outside a synchronized update (DEC
    /// private mode 2026), outside an escape sequence and at a whole character. A screen
    /// read at any other moment may be half drawn. More output can always start another
    /// frame.
    #[must_use]
    pub fn frame_complete(&self) -> bool {
        self.synchronized_since.is_none() && self.state == ParserState::Ground && self.utf8_len == 0
    }

    /// Returns the number of visible rows.
    #[must_use]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Returns the number of visible columns.
    #[must_use]
    pub const fn cols(&self) -> usize {
        self.cols
    }

    /// Returns the configured maximum number of scrollback lines.
    #[must_use]
    pub const fn max_scrollback(&self) -> usize {
        self.max_scrollback
    }

    /// Returns the current number of stored scrollback lines.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Returns the current cursor position as `(row, col)` (0-indexed).
    #[must_use]
    pub const fn cursor(&self) -> (usize, usize) {
        (self.cursor_row, self.cursor_col)
    }

    /// Returns the monotonic screen epoch counter.
    #[must_use]
    pub const fn screen_epoch(&self) -> u64 {
        self.screen_epoch
    }

    /// Returns a read-only reference to the visible 2D character grid.
    #[must_use]
    pub fn grid(&self) -> &[Vec<char>] {
        &self.grid
    }

    /// Feeds an arbitrary byte slice into the VT parser.
    ///
    /// Never panics on any byte sequence and is invariant to chunk boundaries.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        // Each step consumes at least one byte. Keep that upper bound
        // explicit so Kani need not explore impossible extra iterations
        // when the number of printable bytes is symbolic.
        for _ in 0..bytes.len() {
            if rest.is_empty() {
                break;
            }
            let event = self.feed_next(&mut rest);
            self.enqueue(event);
        }
        debug_assert!(rest.is_empty());
    }

    /// Feeds a single byte into the VT parser.
    pub fn feed_byte(&mut self, byte: u8) {
        let event = self.feed_byte_with_status(byte);
        self.enqueue(event);
    }

    fn enqueue(&mut self, event: Option<TerminalStatusEvent>) {
        if let Some(TerminalStatusEvent::Frame(frame)) = event {
            if self.status_frames.len() == MAX_PENDING_STATUS_FRAMES {
                self.status_frames.pop_front();
            }
            self.status_frames.push_back(frame);
        }
    }

    /// Consume one byte or a run of printable ASCII on the current line.
    /// Never read through a control byte. Callers can observe the screen
    /// immediately before a clear or after each status report.
    pub fn feed_next(&mut self, bytes: &mut &[u8]) -> Option<TerminalStatusEvent> {
        let (&first, rest) = bytes.split_first()?;
        if self.state == ParserState::Ground
            && self.utf8_len == 0
            && !self.wrap_pending
            && !self.inserts
            && !self.dim
            && self.states[self.cursor_row].dim == (0, 0)
            && (0x20..=0x7e).contains(&first)
        {
            let row = &mut self.grid[self.cursor_row][self.cursor_col..];
            let mut written = 0;
            let mut changes = 0;
            for (cell, &byte) in row.iter_mut().zip(*bytes) {
                if !(0x20..=0x7e).contains(&byte) {
                    break;
                }
                let ch = char::from(byte);
                changes += u64::from(*cell != ch);
                *cell = ch;
                self.last_char = Some(ch);
                written += 1;
            }
            self.screen_epoch = self.screen_epoch.saturating_add(changes);
            if written == row.len() {
                self.cursor_col = self.cols - 1;
                self.wrap_pending = true;
            } else {
                self.cursor_col += written;
            }
            *bytes = &bytes[written..];
            return None;
        }
        *bytes = rest;
        self.feed_byte_with_status(first)
    }

    /// Feeds a byte and returns its status event immediately instead of queueing it for polling.
    pub fn feed_byte_with_status(&mut self, byte: u8) -> Option<TerminalStatusEvent> {
        match self.state {
            ParserState::Ground => self.handle_ground(byte),
            ParserState::Escape => return self.handle_escape(byte),
            ParserState::CharsetDesignate => match byte {
                0x1B => self.state = ParserState::Escape,
                0x20..=0x2F => {}
                _ => self.state = ParserState::Ground,
            },
            ParserState::Csi => self.handle_csi(byte),
            ParserState::Osc => return self.handle_osc(byte),
            ParserState::OscEsc => return self.handle_osc_esc(byte),
            ParserState::StringIgnore => {
                if byte == 0x07 {
                    self.state = ParserState::Ground;
                } else if byte == 0x1B {
                    self.state = ParserState::StringIgnoreEsc;
                }
            }
            ParserState::StringIgnoreEsc => {
                if byte == b'\\' {
                    self.state = ParserState::Ground;
                } else {
                    // An escape that is not the string's end cancels the string and
                    // starts a sequence of its own, as tmux's passthrough relies on.
                    return self.handle_escape(byte);
                }
            }
        }
        None
    }

    /// Returns the visible screen lines with trailing spaces trimmed.
    #[must_use]
    pub fn visible_lines(&self) -> Vec<String> {
        self.grid
            .iter()
            .map(|row| row_to_trimmed_string(row))
            .collect()
    }

    /// Returns up to `max_lines` trailing lines from scrollback + visible screen,
    /// ignoring trailing empty lines at the bottom of the screen, joined by `'\n'`.
    #[must_use]
    pub fn tail_text(&self, max_lines: usize) -> String {
        if max_lines == 0 {
            return String::new();
        }

        let mut lines: Vec<String> = Vec::with_capacity(self.scrollback.len() + self.grid.len());
        for row in &self.scrollback {
            lines.push(row_to_trimmed_string(row));
        }
        for row in &self.grid {
            lines.push(row_to_trimmed_string(row));
        }

        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }

        let start = lines.len().saturating_sub(max_lines);
        lines[start..].join("\n")
    }

    fn bump_epoch(&mut self) {
        self.screen_epoch = self.screen_epoch.saturating_add(1);
    }

    fn handle_ground(&mut self, byte: u8) {
        if self.utf8_len > 0 {
            if byte & 0xC0 == 0x80 {
                let idx = usize::from(self.utf8_len);
                if idx < self.utf8_buf.len() {
                    self.utf8_buf[idx] = byte;
                    self.utf8_len += 1;
                }
                if self.utf8_len >= self.utf8_expected {
                    let len = usize::from(self.utf8_len).min(self.utf8_buf.len());
                    let ch = std::str::from_utf8(&self.utf8_buf[..len])
                        .ok()
                        .and_then(|s| s.chars().next())
                        .unwrap_or('\u{FFFD}');
                    self.utf8_len = 0;
                    self.utf8_expected = 0;
                    self.put_char(ch);
                }
                return;
            }
            // Broken UTF-8 sequence: emit replacement and fall through to process `byte`.
            self.utf8_len = 0;
            self.utf8_expected = 0;
            self.put_char('\u{FFFD}');
        }

        match byte {
            0x1B => {
                self.state = ParserState::Escape;
            }
            0x0D => {
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            0x0A..=0x0C => {
                self.line_feed();
            }
            0x08 => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                self.wrap_pending = false;
            }
            0x09 => {
                let next_tab = ((self.cursor_col / 8) + 1) * 8;
                self.cursor_col = next_tab.min(self.cols - 1);
                self.wrap_pending = false;
            }
            0x00..=0x1F | 0x7F => {}
            0x20..=0x7E => {
                self.put_char(char::from(byte));
            }
            _ => {
                if byte & 0xE0 == 0xC0 {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 2;
                } else if byte & 0xF0 == 0xE0 {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 3;
                } else if byte & 0xF8 == 0xF0 {
                    self.utf8_buf[0] = byte;
                    self.utf8_len = 1;
                    self.utf8_expected = 4;
                } else {
                    self.put_char('\u{FFFD}');
                }
            }
        }
    }

    fn handle_escape(&mut self, byte: u8) -> Option<TerminalStatusEvent> {
        match byte {
            b'[' => {
                self.csi.reset();
                self.state = ParserState::Csi;
            }
            b']' => {
                self.begin_osc();
            }
            b'P' | b'_' | b'^' | b'X' => {
                self.state = ParserState::StringIgnore;
            }
            // A character set, or another setting that one more byte completes.
            0x20..=0x2F => {
                self.state = ParserState::CharsetDesignate;
            }
            0x1B => {
                self.state = ParserState::Escape;
            }
            b'c' => {
                self.show_alternate(false);
                self.hidden = None;
                self.erase_in_display(3);
                self.soft_reset();
                self.restore_cursor();
                self.synchronized_since = None;
                self.resize_epoch = None;
                self.states.fill(RowState::default());
                self.state = ParserState::Ground;
                return Some(TerminalStatusEvent::FullReset);
            }
            _ => {
                self.state = ParserState::Ground;
                match byte {
                    b'7' => self.save_cursor(),
                    b'8' => self.restore_cursor(),
                    b'D' => self.line_feed(),
                    b'E' => {
                        self.cursor_col = 0;
                        self.line_feed();
                    }
                    b'M' => {
                        self.wrap_pending = false;
                        if self.cursor_row == self.margins.0 {
                            self.insert_rows(self.margins.0, 1);
                        } else {
                            self.cursor_row = self.cursor_row.saturating_sub(1);
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn handle_csi(&mut self, byte: u8) {
        match byte {
            0x1B => {
                self.csi.reset();
                self.state = ParserState::Escape;
            }
            b'0'..=b'9' => {
                self.csi.push_digit(byte - b'0');
            }
            b';' => {
                self.csi.push_separator();
            }
            b'?' | b'>' | b'<' | b'=' => {
                if self.csi.param_count == 0
                    && !self.csi.has_param
                    && self.csi.private_prefix.is_none()
                {
                    self.csi.private_prefix = Some(byte);
                }
            }
            0x20..=0x2F => {
                // One of these names another sequence. None of those draws.
                self.csi.private_prefix = Some(byte);
            }
            0x40..=0x7E => {
                self.csi.finish();
                self.dispatch_csi(byte);
                self.csi.reset();
                self.state = ParserState::Ground;
            }
            _ => {}
        }
    }

    fn begin_osc(&mut self) {
        self.osc_buf.clear();
        self.osc_overflow = false;
        self.state = ParserState::Osc;
    }

    fn finish_osc(&mut self) -> Option<TerminalStatusEvent> {
        let event = if self.osc_overflow {
            None
        } else if self.osc_buf == b"133;A" || self.osc_buf.starts_with(b"133;A;") {
            Some(TerminalStatusEvent::ShellPrompt)
        } else {
            self.osc_buf
                .strip_prefix(OSC_STATUS_PREFIX)
                .and_then(parse_osc_7501_payload)
                .map(TerminalStatusEvent::Frame)
        };
        self.osc_buf.clear();
        self.osc_overflow = false;
        self.state = ParserState::Ground;
        event
    }

    fn handle_osc(&mut self, byte: u8) -> Option<TerminalStatusEvent> {
        match byte {
            0x07 => return self.finish_osc(),
            0x1B => {
                self.state = ParserState::OscEsc;
            }
            _ => {
                if self.osc_buf.len() < MAX_OSC_CAPTURE {
                    self.osc_buf.push(byte);
                } else {
                    self.osc_overflow = true;
                }
            }
        }
        None
    }

    fn handle_osc_esc(&mut self, byte: u8) -> Option<TerminalStatusEvent> {
        match byte {
            b'\\' => return self.finish_osc(),
            b'[' => {
                self.csi.reset();
                self.state = ParserState::Csi;
            }
            b']' => {
                self.begin_osc();
            }
            0x1B => {
                self.state = ParserState::OscEsc;
            }
            _ => {
                self.state = ParserState::Ground;
            }
        }
        None
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        match (self.csi.private_prefix, final_byte) {
            (None, _) => self.dispatch_plain_csi(final_byte),
            (Some(b'?'), b'h' | b'l') => {
                for index in 0..self.csi.param_count {
                    self.set_private_mode(self.csi.param(index), final_byte == b'h');
                }
            }
            (Some(b'!'), b'p') => self.soft_reset(),
            _ => self.note_unread(final_byte),
        }
    }

    /// Most controls that this model doesn't know ask something, or set what the text looks
    /// like or how keys arrive. The others can move or erase something.
    fn note_unread(&mut self, final_byte: u8) {
        let quiet = matches!(final_byte, b'W' | b'c' | b'g'..=b'i' | b'l'..=b'n' | b'p'..=b'u');
        self.unread_moves += u64::from(!quiet);
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        match mode {
            7 => self.wraps = on,
            47 => self.show_alternate(on),
            1047 => {
                if !on && self.alternate {
                    self.blank_rows(0..self.rows);
                }
                self.show_alternate(on);
            }
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            // Asking twice for the same screen changes nothing.
            1049 if on == self.alternate => {}
            1049 if on => {
                self.save_cursor();
                self.show_alternate(true);
                self.blank_rows(0..self.rows);
            }
            1049 => {
                self.show_alternate(false);
                self.restore_cursor();
            }
            // It brackets one redraw, which tells a reader when a frame is whole.
            2026 if on => {
                self.synchronized_since.get_or_insert(self.screen_epoch);
            }
            2026 => self.synchronized_since = None,
            _ => {}
        }
    }

    /// Of all that a program sets for its letters, only dim ink tells a reader something: a client
    /// draws its own words in an empty editor with it.
    fn set_ink(&mut self) {
        let mut at = 0;
        while at < self.csi.param_count.max(1) {
            match self.csi.param(at) {
                0 | 22 => self.dim = false,
                2 => self.dim = true,
                // A colour by its number (`5;n`) or its parts (`2;r;g;b`).
                38 | 48 | 58 => at += if self.csi.param(at + 1) == 5 { 2 } else { 4 },
                _ => {}
            }
            at += 1;
        }
        // The rest of a longer list wasn't kept.
        self.dim &= self.csi.param_count < MAX_CSI_PARAMS;
    }

    fn dispatch_plain_csi(&mut self, final_byte: u8) {
        let n = usize::from(self.csi.param(0).max(1));
        let (top, bottom) = self.margins;
        match final_byte {
            b'A' | b'F' => {
                // The cursor stops at a margin that it doesn't stand beyond.
                let first = if self.cursor_row >= top { top } else { 0 };
                self.cursor_row = self.cursor_row.saturating_sub(n).max(first);
                if final_byte == b'F' {
                    self.cursor_col = 0;
                }
                self.wrap_pending = false;
            }
            b'B' | b'E' | b'e' => {
                let last = if self.cursor_row <= bottom {
                    bottom
                } else {
                    self.rows - 1
                };
                self.cursor_row = self.cursor_row.saturating_add(n).min(last);
                if final_byte == b'E' {
                    self.cursor_col = 0;
                }
                self.wrap_pending = false;
            }
            b'C' | b'a' => {
                self.cursor_col = self.cursor_col.saturating_add(n).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(n);
                self.wrap_pending = false;
            }
            b'G' | b'`' => {
                self.cursor_col = (n - 1).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'd' => {
                self.cursor_row = (n - 1).min(self.rows - 1);
                self.wrap_pending = false;
            }
            b'H' | b'f' => {
                let col = usize::from(self.csi.param(1).max(1)) - 1;
                self.cursor_row = (n - 1).min(self.rows - 1);
                self.cursor_col = col.min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'J' => {
                self.erase_in_display(self.csi.param(0));
            }
            b'K' => {
                self.erase_in_line(self.csi.param(0));
            }
            b'X' | b'P' | b'@' => self.edit_row(final_byte, n),
            b'L' | b'M' => {
                self.wrap_pending = false;
                if (top..=bottom).contains(&self.cursor_row) {
                    self.cursor_col = 0;
                    if final_byte == b'L' {
                        self.insert_rows(self.cursor_row, n);
                    } else {
                        self.delete_rows(self.cursor_row, n);
                    }
                }
            }
            b'S' => self.scroll_up(n),
            b'T' if self.csi.param_count <= 1 => self.insert_rows(top, n),
            b'r' => {
                let last = match usize::from(self.csi.param(1)) {
                    0 => self.rows,
                    row => row.min(self.rows),
                };
                if n < last {
                    self.margins = (n - 1, last - 1);
                    self.cursor_row = 0;
                    self.cursor_col = 0;
                    self.wrap_pending = false;
                }
            }
            b's' if self.csi.param_count == 0 => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'h' | b'l' if self.csi.param(0) == 4 => self.inserts = final_byte == b'h',
            b'm' => self.set_ink(),
            b'I' => {
                self.cursor_col = ((self.cursor_col / 8 + n) * 8).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'Z' => {
                self.cursor_col = self.cursor_col.div_ceil(8).saturating_sub(n) * 8;
                self.wrap_pending = false;
            }
            b'b' => {
                if let Some(ch) = self.last_char {
                    for _ in 0..n.min(self.rows * self.cols) {
                        self.put_char(ch);
                    }
                }
            }
            _ => self.note_unread(final_byte),
        }
    }

    fn save_cursor(&mut self) {
        self.saved = SavedCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            wrap_pending: self.wrap_pending,
            dim: self.dim,
        };
    }

    fn restore_cursor(&mut self) {
        self.cursor_row = self.saved.row.min(self.rows - 1);
        self.cursor_col = self.saved.col.min(self.cols - 1);
        self.wrap_pending = self.saved.wrap_pending && self.cursor_col + 1 == self.cols;
        self.dim = self.saved.dim;
    }

    /// What `CSI ! p` sets back. The text and the cursor stay.
    fn soft_reset(&mut self) {
        self.saved = SavedCursor::default();
        self.margins = (0, self.rows - 1);
        self.wraps = true;
        self.inserts = false;
        self.dim = false;
    }

    /// Shows the alternate screen or the main one. Both keep their rows and their saved
    /// cursor, and share the rest.
    fn show_alternate(&mut self, on: bool) {
        if on == self.alternate {
            return;
        }
        self.alternate = on;
        self.wrap_pending = false;
        let undrawn = !self.drawn_since_resize();
        let hidden = self.hidden.get_or_insert_with(|| {
            Box::new(HiddenScreen {
                grid: vec![vec![' '; self.cols]; self.rows],
                states: vec![RowState::default(); self.rows],
                saved: SavedCursor::default(),
                undrawn: false,
            })
        });
        std::mem::swap(&mut self.grid, &mut hidden.grid);
        std::mem::swap(&mut self.states, &mut hidden.states);
        std::mem::swap(&mut self.saved, &mut hidden.saved);
        let undrawn = std::mem::replace(&mut hidden.undrawn, undrawn);
        self.bump_epoch();
        self.resize_epoch = undrawn.then_some(self.screen_epoch);
    }

    fn erase_in_display(&mut self, mode: u16) {
        let mut changed = false;
        match mode {
            0 => {
                let first_whole = self.cursor_row + usize::from(self.cursor_col != 0);
                self.states[first_whole..].fill(RowState::default());
                for col in self.cursor_col..self.cols {
                    if self.grid[self.cursor_row][col] != ' ' {
                        self.grid[self.cursor_row][col] = ' ';
                        changed = true;
                    }
                }
                for row in (self.cursor_row + 1)..self.rows {
                    for cell in &mut self.grid[row] {
                        if *cell != ' ' {
                            *cell = ' ';
                            changed = true;
                        }
                    }
                }
            }
            1 => {
                for row in 0..self.cursor_row {
                    for cell in &mut self.grid[row] {
                        if *cell != ' ' {
                            *cell = ' ';
                            changed = true;
                        }
                    }
                }
                for col in 0..=self.cursor_col {
                    if self.grid[self.cursor_row][col] != ' ' {
                        self.grid[self.cursor_row][col] = ' ';
                        changed = true;
                    }
                }
            }
            2 | 3 => {
                // ED 3 can clear just the scrollback on the host.
                if mode == 2 {
                    self.states.fill(RowState::default());
                }
                for row in 0..self.rows {
                    for cell in &mut self.grid[row] {
                        if *cell != ' ' {
                            *cell = ' ';
                            changed = true;
                        }
                    }
                }
                if mode == 3 && !self.scrollback.is_empty() {
                    self.scrollback.clear();
                    changed = true;
                }
            }
            _ => {}
        }

        if changed {
            self.bump_epoch();
        }
    }

    fn erase_in_line(&mut self, mode: u16) {
        let mut changed = false;
        if mode == 2 || (mode == 0 && self.cursor_col == 0) {
            self.states[self.cursor_row] = RowState::default();
        }
        let row = &mut self.grid[self.cursor_row];
        match mode {
            0 => {
                for cell in &mut row[self.cursor_col..self.cols] {
                    if *cell != ' ' {
                        *cell = ' ';
                        changed = true;
                    }
                }
            }
            1 => {
                for cell in &mut row[0..=self.cursor_col] {
                    if *cell != ' ' {
                        *cell = ' ';
                        changed = true;
                    }
                }
            }
            2 => {
                for cell in row.iter_mut() {
                    if *cell != ' ' {
                        *cell = ' ';
                        changed = true;
                    }
                }
            }
            _ => {}
        }

        if changed {
            self.bump_epoch();
        }
    }

    /// Erases (`X`), deletes (`P`), or inserts (`@`) characters at the cursor. The rest of
    /// the row moves for the last two.
    fn edit_row(&mut self, final_byte: u8, n: usize) {
        self.wrap_pending = false;
        // What stood at the cursor and after it can be somewhere else now.
        let dim = &mut self.states[self.cursor_row].dim;
        dim.1 = dim.1.min(self.cursor_col);
        if dim.0 >= dim.1 {
            *dim = (0, 0);
        }
        let row = &mut self.grid[self.cursor_row][self.cursor_col..];
        let n = n.min(row.len());
        let blank = match final_byte {
            b'P' => {
                row.rotate_left(n);
                row.len() - n..row.len()
            }
            b'@' => {
                row.rotate_right(n);
                0..n
            }
            _ => 0..n,
        };
        row[blank].fill(' ');
        self.bump_epoch();
    }

    /// Puts `n` blank rows at `at`. The rows from there to the lower margin move down, and the
    /// last ones are lost.
    fn insert_rows(&mut self, at: usize, n: usize) {
        let end = self.margins.1 + 1;
        let n = n.min(end - at);
        for row in (at + n..end).rev() {
            self.swap_rows(row, row - n);
        }
        self.blank_rows(at..at + n);
    }

    /// Takes `n` rows away at `at`. The rows below move up, and blank ones follow them.
    fn delete_rows(&mut self, at: usize, n: usize) {
        let end = self.margins.1 + 1;
        let n = n.min(end - at);
        for row in at..end - n {
            self.swap_rows(row, row + n);
        }
        self.blank_rows(end - n..end);
    }

    /// Rows move by swapping. The verifier runs out of memory on a slice that rotates.
    fn swap_rows(&mut self, a: usize, b: usize) {
        self.grid.swap(a, b);
        self.states.swap(a, b);
    }

    fn blank_rows(&mut self, rows: std::ops::Range<usize>) {
        self.states[rows.clone()].fill(RowState::default());
        for row in &mut self.grid[rows] {
            row.fill(' ');
        }
        self.bump_epoch();
    }

    fn put_char(&mut self, ch: char) {
        self.last_char = Some(ch);
        if std::mem::take(&mut self.wrap_pending) && self.wraps {
            if self.states[self.cursor_row].uneven {
                // A terminal can have room for more of this row, and then draws the next one
                // where this one ends.
                self.states.iter_mut().for_each(|row| row.uneven = true);
            }
            self.cursor_col = 0;
            self.line_feed();
        }
        if !one_column(ch) {
            self.states[self.cursor_row].uneven = true;
        }

        if self.inserts {
            self.edit_row(b'@', 1);
        }
        let row = &mut self.grid[self.cursor_row];
        let was_dim = self.states[self.cursor_row].ink(row, self.cursor_col, self.dim);
        let old = std::mem::replace(&mut row[self.cursor_col], ch);
        // The same letter in ordinary ink: a person can have taken over the client's own words.
        if old != ch || (was_dim && !self.dim && ch != ' ') {
            self.bump_epoch();
        }

        if self.cursor_col + 1 < self.cols {
            self.cursor_col += 1;
        } else {
            self.wrap_pending = true;
        }
    }

    fn line_feed(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.margins.1 {
            self.scroll_up(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    /// Moves the rows between the margins up. Those that leave the top of the screen go to the
    /// scrollback.
    fn scroll_up(&mut self, n: usize) {
        let (top, bottom) = self.margins;
        for _ in 0..n.min(bottom + 1 - top) {
            for row in top..bottom {
                self.swap_rows(row, row + 1);
            }
            self.states[bottom] = RowState::default();
            let last = &mut self.grid[bottom];
            if self.max_scrollback == 0 || top > 0 {
                last.fill(' ');
            } else {
                let mut blank = if self.scrollback.len() == self.max_scrollback {
                    self.scrollback.pop_front().expect("full scrollback")
                } else {
                    Vec::new()
                };
                // Scrollback rows may still have the width that preceded a resize.
                blank.clear();
                blank.resize(self.cols, ' ');
                self.scrollback.push_back(std::mem::replace(last, blank));
            }
        }
        self.bump_epoch();
    }

    fn push_scrollback(&mut self, row: Vec<char>) {
        if self.max_scrollback == 0 {
            return;
        }
        while self.scrollback.len() >= self.max_scrollback {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(row);
    }
}

fn row_to_trimmed_string(row: &[char]) -> String {
    let end = row.iter().rposition(|&c| c != ' ').map_or(0, |idx| idx + 1);
    row[..end].iter().collect()
}

#[cfg(test)]
mod second_model;

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn assert_invariants(screen: &VtScreen, rows: usize, cols: usize, max_scrollback: usize) {
        assert_eq!(screen.rows(), rows);
        assert_eq!(screen.cols(), cols);
        assert_eq!(screen.grid().len(), rows);
        assert_eq!(screen.states.len(), rows);
        for row in screen.grid() {
            assert_eq!(row.len(), cols);
        }
        assert!(screen.scrollback_len() <= max_scrollback);
        let (r, c) = screen.cursor();
        assert!(r < rows);
        assert!(c < cols);
        assert!(screen.margins.0 <= screen.margins.1 && screen.margins.1 < rows);
    }

    /// Runs one of the listed controls. Each has a branch of its own, so that the verifier
    /// follows one at a time.
    macro_rules! dispatch_one {
        ($screen:ident, $control:ident, $($byte:literal)+) => {
            match $control {
                $($byte => $screen.dispatch_csi($byte),)+
                _ => kani::assume(false),
            }
        };
    }

    // The next two hold together for any two bytes. A parser state that is a constant keeps
    // the verifier away from the controls that two bytes can't finish.
    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_arbitrary_byte_feed_invariants() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 1;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        let bytes: [u8; 2] = kani::any();
        let mut rest = &bytes[..];
        let prev_epoch = screen.screen_epoch;
        screen.feed_next(&mut rest);
        kani::assume(screen.state == ParserState::Ground);
        screen.state = ParserState::Ground;
        screen.feed_next(&mut rest);
        kani::cover!(
            screen.screen_epoch > prev_epoch,
            "byte input advances epoch"
        );

        assert!(rest.is_empty());
        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_escaped_byte_invariants() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 1;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        screen.feed(b"X");
        let byte = kani::any();
        let prev_epoch = screen.screen_epoch;
        screen.feed(&[0x1b, byte]);
        kani::cover!(
            byte == b'M' && screen.grid[1][0] == 'X',
            "escape moves the rows down"
        );

        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_csi_cursor_moves_and_erases_invariants() {
        let rows = 2;
        let cols = 3;
        let max_scrollback = 2;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        screen.feed_byte(b'X');
        let p0: u16 = kani::any();
        let final_byte: u8 = kani::any();

        screen.csi.reset();
        screen.csi.params[0] = p0;
        screen.csi.params[1] = kani::any();
        screen.csi.param_count = 2;

        let prev_epoch = screen.screen_epoch;
        dispatch_one!(screen, final_byte, b'A' b'B' b'C' b'D' b'E' b'F' b'G' b'd' b'H' b'f' b'J' b'K' b'm');
        kani::cover!(
            final_byte == b'H' && screen.cursor() == (1, 2),
            "cursor reaches corner"
        );
        kani::cover!(final_byte == b'J' && p0 == 2, "full display erase command");

        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    /// Any letter in any ink, in a row that can have a part in dim ink.
    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_ink_of_a_letter_invariants() {
        let rows = 1;
        let cols = 3;
        let max_scrollback = 0;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        let prev_epoch = screen.screen_epoch;
        let whole =
            |(start, end): (usize, usize)| (start, end) == (0, 0) || (start < end && end <= cols);
        let dim = (kani::any(), kani::any());
        kani::assume(whole(dim));
        screen.states[0].dim = dim;
        let row: [char; 3] = kani::any();
        screen.states[0].ink(&row, kani::any_where(|col| *col < cols), kani::any());
        assert!(whole(screen.states[0].dim));
        kani::cover!(
            dim == (0, 1) && screen.states[0].dim == (0, 3),
            "a letter joins the part over a blank"
        );

        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn proof_scrollback_cap_under_repeated_line_feeds() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 2;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        let steps: u8 = kani::any();
        kani::assume(steps <= 4);

        let mut prev_epoch = screen.screen_epoch;
        for _ in 0..steps {
            screen.put_char('A');
            screen.line_feed();
            assert!(screen.screen_epoch >= prev_epoch);
            prev_epoch = screen.screen_epoch;
            assert_invariants(&screen, rows, cols, max_scrollback);
        }
        kani::cover!(
            steps == 4 && screen.scrollback_len() == max_scrollback,
            "scrollback cap reached"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_printable_run_stops_at_wrap_and_before_the_next_status_or_clear() {
        let mut screen = VtScreen::new(2, 6, 1);
        let mut bytes = &b"123456\rabc\x1b[2J"[..];
        assert_eq!(screen.feed_next(&mut bytes), None);
        assert_eq!(bytes, b"\rabc\x1b[2J");
        assert!(screen.wrap_pending);
        assert_eq!(screen.feed_next(&mut bytes), None);
        assert_eq!(bytes, b"abc\x1b[2J");
        screen.screen_epoch = u64::MAX - 1;
        assert_eq!(screen.feed_next(&mut bytes), None);
        assert_eq!(screen.screen_epoch(), u64::MAX);
        assert_eq!(screen.visible_lines()[0], "abc456");
        assert_eq!(bytes, b"\x1b[2J");
    }

    #[test]
    fn basic_ascii_and_controls() {
        let mut s = VtScreen::new(4, 10, 5);
        assert_eq!(s.screen_epoch, 0);

        s.feed(b"hello\r\nworld");
        assert_eq!(s.visible_lines(), vec!["hello", "world", "", ""]);
        assert_eq!(s.tail_text(5), "hello\nworld");
        assert!(s.screen_epoch > 0);
    }

    #[test]
    fn backspace_and_tab() {
        let mut s = VtScreen::new(2, 20, 0);
        s.feed(b"abx\x08c\tZ");
        // "abc" ends at col 3 -> tab moves to col 8 -> 'Z' at col 8
        assert_eq!(s.visible_lines()[0], "abc     Z");
    }

    #[test]
    fn utf8_across_chunks() {
        let mut s = VtScreen::new(2, 20, 0);
        let text = "■ You’ve hit limit";
        for &b in text.as_bytes() {
            s.feed(&[b]);
        }
        assert_eq!(s.visible_lines()[0], text);
    }

    #[test]
    fn csi_cursor_and_erase() {
        let mut s = VtScreen::new(3, 10, 0);
        s.feed(b"1234567890");
        s.feed(b"\x1b[2;3Habc");
        s.feed(b"\x1b[1;5H\x1b[0K"); // erase row 0 from col 4 to end
        assert_eq!(s.visible_lines(), vec!["1234", "  abc", ""]);

        s.feed(b"\x1b[2;4H\x1b[1K"); // erase row 1 from col 0..=3
        assert_eq!(s.visible_lines(), vec!["1234", "    c", ""]);

        s.feed(b"\x1b[2J");
        assert_eq!(s.visible_lines(), vec!["", "", ""]);
    }

    // Antigravity redraws with these. A row that one of them moves or erases would
    // otherwise stay where it was, inside the next menu.
    #[test]
    fn characters_and_rows_move_the_way_a_terminal_moves_them() {
        let before = ["abcdefghij", "second", "third"];
        let after = |bytes: &str| {
            let mut s = VtScreen::new(3, 10, 4);
            s.feed(before.join("\r\n").as_bytes());
            s.feed(bytes.as_bytes());
            s
        };
        for (bytes, rows) in [
            // Erase, delete, and insert characters.
            ("\x1b[1;3H\x1b[2X", ["ab  efghij", "second", "third"]),
            ("\x1b[1;3H\x1b[99X", ["ab", "second", "third"]),
            ("\x1b[1;3H\x1b[2P", ["abefghij", "second", "third"]),
            ("\x1b[1;3H\x1b[2@", ["ab  cdefgh", "second", "third"]),
            // Insert and delete rows, and scroll all of them.
            ("\x1b[2;3H\x1b[L", ["abcdefghij", "", "second"]),
            ("\x1b[2;3H\x1b[M", ["abcdefghij", "third", ""]),
            ("\x1b[2;3H\x1b[9M", ["abcdefghij", "", ""]),
            ("\x1b[2;3H\x1b[S", ["second", "third", ""]),
            ("\x1b[2;3H\x1b[T", ["", "abcdefghij", "second"]),
            // One row up from the first one scrolls, and the last character comes again.
            ("\x1b[1;3H\x1bM", ["", "abcdefghij", "second"]),
            ("\x1b[2;3H-\x1b[3b", ["abcdefghij", "se----", "third"]),
        ] {
            assert_eq!(after(bytes).visible_lines(), rows, "{bytes:?}");
        }
        for (bytes, cursor) in [
            ("\x1b[2;3H\x1bM", (0, 2)),
            ("\x1b[1;10H\x1b[Z", (0, 8)),
            ("\x1b[1;9H\x1b[2Z", (0, 0)),
            ("\x1b[1;3H\x1b[I", (0, 8)),
            ("\x1b[1;3H\x1b[6`", (0, 5)),
            // The same last byte after a space or a mark belongs to another sequence.
            ("\x1b[2;3H\x1b[2 @\x1b[#P", (1, 2)),
        ] {
            let s = after(bytes);
            assert_eq!(s.visible_lines(), before, "{bytes:?}");
            assert_eq!(s.cursor(), cursor, "{bytes:?}");
        }
    }

    // Claude Code sets the margins back at its start, between the two halves of a saved cursor.
    #[test]
    fn rows_move_between_the_margins_only() {
        for (bytes, rows, cursor) in [
            // Setting the margins puts the cursor at the top left.
            ("\x1b[4;3H\x1b[2;4r", ["1", "2", "3", "4", "5"], (0, 0)),
            (
                "\x1b[4;3H\x1b7\x1b[r\x1b8",
                ["1", "2", "3", "4", "5"],
                (3, 2),
            ),
            // Margins that hold no two rows change nothing.
            ("\x1b[4;3H\x1b[4;4r", ["1", "2", "3", "4", "5"], (3, 2)),
            ("\x1b[2;4r\x1b[3;3H\x1b[L", ["1", "2", "", "3", "5"], (2, 0)),
            ("\x1b[2;4r\x1b[3;3H\x1b[M", ["1", "2", "4", "", "5"], (2, 0)),
            // Beyond the margins neither of them does anything.
            (
                "\x1b[2;4r\x1b[5;3H\x1b[L\x1b[M",
                ["1", "2", "3", "4", "5"],
                (4, 2),
            ),
            ("\x1b[2;4r\x1b[S", ["1", "3", "4", "", "5"], (0, 0)),
            ("\x1b[2;4r\x1b[2T", ["1", "", "", "2", "5"], (0, 0)),
            // Down and up scroll at the margins, and stop at the ends of the screen.
            ("\x1b[2;4r\x1b[4;3H\n", ["1", "3", "4", "", "5"], (3, 2)),
            ("\x1b[2;4r\x1b[4;3H\x1bD", ["1", "3", "4", "", "5"], (3, 2)),
            ("\x1b[2;4r\x1b[4;3H\x1bE", ["1", "3", "4", "", "5"], (3, 0)),
            ("\x1b[2;4r\x1b[2;3H\x1bM", ["1", "", "2", "3", "5"], (1, 2)),
            (
                "\x1b[2;4r\x1b[5;3H\n\x1bD",
                ["1", "2", "3", "4", "5"],
                (4, 2),
            ),
            ("\x1b[2;4r\x1b[1;3H\x1bM", ["1", "2", "3", "4", "5"], (0, 2)),
            (
                "\x1b[2;4r\x1b[3;3H\x1b[9A",
                ["1", "2", "3", "4", "5"],
                (1, 2),
            ),
            (
                "\x1b[2;4r\x1b[3;3H\x1b[9B",
                ["1", "2", "3", "4", "5"],
                (3, 2),
            ),
            (
                "\x1b[2;4r\x1b[!p\x1b[5;1H\n",
                ["2", "3", "4", "5", ""],
                (4, 0),
            ),
        ] {
            let mut s = VtScreen::new(5, 10, 4);
            s.feed(b"1\r\n2\r\n3\r\n4\r\n5");
            s.feed(bytes.as_bytes());
            assert_eq!(s.visible_lines(), rows, "{bytes:?}");
            assert_eq!(s.cursor(), cursor, "{bytes:?}");
        }
    }

    // Antigravity draws without wrapping. A long row would otherwise push the menu down.
    #[test]
    fn a_full_row_goes_on_only_while_the_terminal_wraps() {
        let mut s = VtScreen::new(2, 5, 0);
        s.feed(b"\x1b[?7labcdefg");
        assert_eq!(s.visible_lines(), ["abcdg", ""]);
        s.feed(b"\r\x1b[?7habcdefg");
        assert_eq!(s.visible_lines(), ["abcde", "fg"]);
        s.feed(b"\x1b[1;2H\x1b[4h--\x1b[4l+");
        assert_eq!(s.visible_lines(), ["a--+c", "fg"]);
    }

    #[test]
    fn the_alternate_screen_has_rows_and_a_cursor_of_its_own() {
        let mut s = VtScreen::new(3, 10, 0);
        s.feed(b"shell\r\n$ ");
        for (on, off) in [
            ("\x1b[?1049h", "\x1b[?1049l"),
            ("\x1b7\x1b[?47h", "\x1b[?47l\x1b8"),
        ] {
            let epoch = s.screen_epoch();
            s.feed(on.as_bytes());
            assert_eq!(s.visible_lines(), ["", "", ""], "{on:?}");
            assert!(s.screen_epoch() > epoch);
            s.feed(b"\x1b[3;4Hmenu\x1b7\x1b[1;1H\x1b8");
            assert_eq!(s.cursor(), (2, 7));
            s.feed(b"\x1b[2J");
            s.feed(off.as_bytes());
            assert_eq!(s.visible_lines(), ["shell", "$", ""], "{off:?}");
            assert_eq!(s.cursor(), (1, 2));
        }
        // A client can leave a screen that it never entered.
        s.feed(b"\x1b[3;4H\x1b[?1049l");
        assert_eq!(s.cursor(), (2, 3));
        s.feed(b"\x1b[2;3H");
        // The main screen has nothing drawn for a width that came while it was hidden.
        s.feed(b"\x1b[?1049h");
        s.resize(3, 12);
        s.feed(b"menu");
        assert!(s.drawn_since_resize());
        s.feed(b"\x1b[?1049l");
        assert!(!s.drawn_since_resize());
        assert_eq!(s.stale_rows(), 3);
        s.feed(b"\x1b[2J\x1b[H$ ");
        assert!(s.drawn_since_resize());
        assert_eq!(s.stale_rows(), 0);
        s.feed(b"\x1b[?1049hmenu\x1bc");
        assert_eq!(s.visible_lines(), ["", "", ""]);
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.visible_lines(), ["", "", ""]);
    }

    fn stale(s: &VtScreen) -> Vec<bool> {
        s.states.iter().map(|row| row.stale).collect()
    }

    // The model gives each character one cell. Marks, joiners, and emoji have another width.
    #[test]
    fn a_row_with_a_character_of_another_width_stays_marked_until_it_is_erased() {
        let uneven = |s: &VtScreen| s.states.iter().map(|row| row.uneven).collect::<Vec<_>>();
        for text in ["✅", "日", "e\u{301}", "❤\u{fe0f}", "\u{ad}", "\u{1f971}"] {
            let mut s = VtScreen::new(3, 10, 0);
            s.feed(format!("“✓” → … ·\r\n{text} 1\r\n⏺ ❯ ─ 1").as_bytes());
            assert_eq!(uneven(&s), [false, true, false], "{text:?}");
            // No such character is left, but what follows it can be in another column.
            s.feed(b"\x1b[2;1H12\x1b[1;1H\x1bM");
            assert_eq!(uneven(&s), [false, false, true], "{text:?}");
            assert_eq!(s.uneven_rows(2), 0);
            assert_eq!(s.uneven_rows(3), 3);
            s.resize(4, 12);
            assert_eq!(uneven(&s), [false, false, true, false], "{text:?}");
            s.feed(b"\x1b[3;2H\x1b[K");
            assert_eq!(s.uneven_rows(4), 3);
            s.feed(b"\r\x1b[K");
            assert_eq!(s.uneven_rows(4), 0);
        }
        // Seven columns on a terminal, and ten cells here. The rows below can be shifted.
        let mut s = VtScreen::new(4, 9, 0);
        s.feed("e\u{301}e\u{301}e\u{301}1234\r\n2\r\n3\x1b[2;1H\x1b[2K".as_bytes());
        assert_eq!(uneven(&s), [true, false, true, true]);
    }

    #[test]
    fn a_row_from_another_size_stays_marked_where_it_moves_to() {
        let mut s = VtScreen::new(3, 10, 0);
        s.feed(b"first\r\nsecond\r\nthird");
        s.resize(3, 12);
        s.feed(b"\x1b[2;1H\x1b[2K");
        assert_eq!(stale(&s), [true, false, true]);
        s.feed(b"\x1b[1;1H\x1bM");
        assert_eq!(stale(&s), [false, true, false]);
        s.feed(b"\x1b[M");
        assert_eq!(stale(&s), [true, false, false]);
        s.feed(b"\x1b[S");
        assert_eq!(s.stale_rows(), 0);
    }

    #[test]
    fn a_control_that_moves_something_and_isnt_known_is_counted() {
        for (bytes, unread) in [
            // Back by columns and rows, and parts of the screen erased.
            ("\x1b[3j\x1b[2k", 2),
            ("\x1b[?2J\x1b[?K\x1b[1;1;2;2$z", 3),
            // These are known, or belong to the keyboard, colours, and modes.
            (
                "\x1b[2;3r\x1b7one\x1b8\x1bD\x1bE\x1b[3a\x1b[s\x1b[u\x1b[2L\x1b[2M",
                0,
            ),
            (
                "\x1b[>1u\x1b[<u\x1b[?u\x1b[1m\x1b[?25l\x1b[6n\x1b[2 q\x1b[22;0t\x1b[?5W",
                0,
            ),
        ] {
            let mut s = VtScreen::new(3, 10, 0);
            s.feed(bytes.as_bytes());
            assert_eq!(s.unread_moves(), unread, "{bytes:?}");
        }
    }

    #[test]
    fn synchronized_redraws_retain_the_epoch_of_the_displayed_grid() {
        let mut s = VtScreen::new(3, 10, 0);
        s.feed(b"first");
        let first = s.screen_epoch();
        for bytes in [
            b"\x1b[?2026h\x1b[2J".as_slice(),
            b"second",
            b"\x1b[?25;2026h",
            b"\x1b[?20",
        ] {
            s.feed(bytes);
            assert_eq!(s.synchronized_since(), Some(first));
            assert!(!s.frame_complete());
        }
        s.feed(b"26l");
        assert_eq!(s.synchronized_since(), None);
        assert!(s.frame_complete());
        let second = s.screen_epoch();
        assert!(second > first);
        s.feed(b"\x1b[?2026h");
        assert_eq!(s.synchronized_since(), Some(second));
        s.feed(b"\x1bc");
        assert_eq!(s.synchronized_since(), None);
        assert!(s.frame_complete());
    }

    #[test]
    fn a_frame_is_whole_between_synchronized_updates_and_sequences() {
        let mut s = VtScreen::new(3, 10, 0);
        assert!(s.frame_complete());
        s.feed(b"abc");
        assert!(s.frame_complete());
        // DEC private mode 2026 brackets one redraw. Toggling it draws nothing.
        let epoch = s.screen_epoch;
        s.feed(b"\x1b[?2026h");
        assert!(!s.frame_complete());
        s.feed(b"def\r\n");
        assert!(!s.frame_complete());
        s.feed(b"\x1b[?25l\x1b[?2026$p");
        assert!(
            !s.frame_complete(),
            "other modes and a query change nothing"
        );
        s.feed(b"\x1b[?2026l");
        assert!(s.frame_complete());
        assert_eq!(s.visible_lines(), vec!["abcdef", "", ""]);
        s.feed(b"\x1b[?25;2026h\x1b[?2026l");
        assert!(s.frame_complete(), "listed with other modes");
        assert_eq!(s.screen_epoch, epoch + 3);
        // Without the private prefix it is another sequence.
        s.feed(b"\x1b[2026h");
        assert!(s.frame_complete());
        // An unfinished escape sequence, string or character is not a whole frame.
        for partial in [
            &b"\x1b"[..],
            b"\x1b[12",
            b"\x1b]0;title",
            b"\x1bPq",
            b"\xe2\x9d",
        ] {
            let mut s = VtScreen::new(3, 10, 0);
            s.feed(partial);
            assert!(!s.frame_complete(), "{partial:?}");
        }
    }

    // Regression: inside tmux, Claude Code wraps its background-colour query in tmux's
    // passthrough, `ESC P tmux; ESC ESC ] 11;? BEL ESC \`. The escape inside the string
    // ended it and the rest, `11;?`, was drawn as text, over a permission dialog's choices.
    #[test]
    fn an_escape_inside_a_device_control_string_starts_a_new_sequence() {
        let mut s = VtScreen::new(2, 20, 0);
        s.feed(b"ab\x1bPtmux;\x1b\x1b]11;?\x07\x1b\\cd");
        assert_eq!(s.visible_lines()[0], "abcd");
        // The usual ending still ends it, and so does a new CSI.
        s.feed(b"\x1bPq#0\x1b\\e\x1bPq\x1b[2K\rf");
        assert_eq!(s.visible_lines()[0], "f");
    }

    #[test]
    fn a_new_width_is_undrawn_until_the_screen_changes() {
        let mut s = VtScreen::new(3, 10, 4);
        assert!(s.drawn_since_resize());
        s.feed(b"hello");
        s.resize(3, 10);
        assert!(s.drawn_since_resize(), "the same size");
        // Rows are kept whole when only the height changes.
        s.resize(5, 10);
        assert!(s.drawn_since_resize());
        s.resize(5, 4);
        assert!(!s.drawn_since_resize());
        assert_eq!(s.visible_lines()[0], "hell");
        // Nothing visible changed: a mode, a cursor move, the same text again.
        s.feed(b"\x1b[?25h\x1b[1;1Hhell");
        assert!(!s.drawn_since_resize());
        // Another height keeps the cut rows unread, and so does growing back.
        s.resize(4, 4);
        assert!(!s.drawn_since_resize());
        s.resize(4, 10);
        assert!(!s.drawn_since_resize());
        s.feed(b"\x1b[1;1HHello");
        assert!(s.drawn_since_resize());
    }

    #[test]
    fn captures_native_status_frames_across_chunk_boundaries() {
        use crate::osc7501::{BlockedKind, ProgramStatus, StatusFrame};

        let stream: &[u8] = b"\x1b]7501;?\x07hi\x1b]0;title\x07\
\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=dHJ1c3QgdGhpcyBmb2xkZXI=\x07\
\x1b]7501;state=idle:app=codex\x1b\\";

        let mut whole = VtScreen::new(2, 20, 0);
        whole.feed(stream);
        let frames = whole.take_status_frames();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0], StatusFrame::Query);
        let StatusFrame::Report(blocked) = &frames[1] else {
            panic!("expected a report");
        };
        assert_eq!(blocked.state, ProgramStatus::Blocked);
        assert_eq!(blocked.kind, Some(BlockedKind::Permission));
        assert_eq!(blocked.message.as_deref(), Some("trust this folder"));
        let StatusFrame::Report(idle) = &frames[2] else {
            panic!("expected a report");
        };
        assert_eq!(
            (idle.state, idle.app.as_str()),
            (ProgramStatus::Idle, "codex")
        );
        assert!(whole.take_status_frames().is_empty(), "frames drain once");
        assert_eq!(whole.visible_lines()[0], "hi");

        let mut bytewise = VtScreen::new(2, 20, 0);
        for &b in stream {
            bytewise.feed(&[b]);
        }
        assert_eq!(bytewise.take_status_frames(), frames);
    }

    #[test]
    fn full_reset_clears_the_screen_and_history_and_starts_drawing_at_home() {
        let mut screen = VtScreen::new(2, 12, 6);
        screen.feed(b"history\r\nold row\r\nquestion\x1b[?2026h");
        assert!(!screen.frame_complete());
        assert!(screen.scrollback_len() > 0);
        let epoch = screen.screen_epoch();
        screen.feed(b"\x1bc");
        assert!(screen.tail_text(6).is_empty());
        assert!(screen.screen_epoch() > epoch);
        assert!(screen.frame_complete());
        assert!(screen.drawn_since_resize());
        screen.feed(b"new");
        assert_eq!(screen.visible_lines(), ["new", ""]);
    }

    #[test]
    fn ordered_status_events_recognize_prompt_start_and_full_reset() {
        // Lookalike OSC commands and other shell markers must not withdraw a question.
        let bytes = b"\x1b]1337;A\x07\x1b]133;AA\x07\x1b]133;B\x07\x1b[!p\
\x1b]7501;?\x07\x1b]133;A;aid=fixture\x1b\\\x1bc\x1b]133;A\x07\x1b]7501;?\x07";
        let mut screen = VtScreen::new(2, 20, 0);
        let events: Vec<_> = bytes
            .iter()
            .filter_map(|&byte| screen.feed_byte_with_status(byte))
            .collect();
        assert_eq!(
            events,
            [
                TerminalStatusEvent::Frame(StatusFrame::Query),
                TerminalStatusEvent::ShellPrompt,
                TerminalStatusEvent::FullReset,
                TerminalStatusEvent::ShellPrompt,
                TerminalStatusEvent::Frame(StatusFrame::Query),
            ]
        );
        assert!(screen.take_status_frames().is_empty());
    }

    #[test]
    fn oversized_and_aborted_osc_payloads_are_dropped_without_growing() {
        let mut s = VtScreen::new(2, 20, 0);
        s.feed(b"\x1b]7501;state=idle:app=");
        s.feed(&vec![b'a'; MAX_OSC_CAPTURE * 4]);
        s.feed(b"\x07");
        assert!(s.take_status_frames().is_empty());
        assert!(s.osc_buf.capacity() <= MAX_OSC_CAPTURE * 2);

        // An OSC abandoned by a new escape sequence must not leak into the next one.
        s.feed(b"\x1b]7501;state=working\x1b[31m\x1b]7501;state=done:app=x\x07");
        let frames = s.take_status_frames();
        assert_eq!(frames.len(), 1);

        for _ in 0..(MAX_PENDING_STATUS_FRAMES * 3) {
            s.feed(b"\x1b]7501;state=idle:app=x\x07");
        }
        assert_eq!(s.take_status_frames().len(), MAX_PENDING_STATUS_FRAMES);
    }

    #[test]
    fn recycled_rows_are_blank_at_the_current_width_after_wrap_and_resize() {
        for limit in [0, 1, 3] {
            let mut screen = VtScreen::new(1, 3, limit);
            screen.feed(b"abcdefghi");
            screen.resize(1, 7);
            screen.feed(b"\r\nX");
            assert_eq!(screen.grid()[0], ['X', ' ', ' ', ' ', ' ', ' ', ' ']);
            let epoch = screen.screen_epoch;
            screen.feed(b"\r\n");
            assert_eq!(screen.grid()[0], [' '; 7]);
            assert!(screen.screen_epoch > epoch);
            assert_eq!(screen.scrollback_len(), limit);
            if limit != 0 {
                assert_eq!(screen.scrollback.back().unwrap()[0], 'X');
            }
        }
    }

    #[test]
    fn resize_keeps_recent_output_and_stays_in_bounds() {
        let mut s = VtScreen::new(4, 10, 8);
        s.feed(b"one\r\ntwo\r\nthree\r\nfour");
        let before = s.screen_epoch;

        s.resize(2, 6);
        assert!(s.screen_epoch > before);
        assert_eq!((s.rows(), s.cols()), (2, 6));
        assert_eq!(s.visible_lines(), vec!["three", "four"]);
        assert_eq!(s.tail_text(8), "one\ntwo\nthree\nfour");
        assert_eq!(s.cursor(), (1, 4));

        s.resize(5, 30);
        assert_eq!(s.visible_lines(), vec!["three", "four", "", "", ""]);
        s.feed(b"\x1b[5;30HZ");
        assert_eq!(s.cursor(), (4, 29));

        // Blank rows below the cursor are dropped before content scrolls away.
        let mut t = VtScreen::new(6, 8, 4);
        t.feed(b"top\r\nnext");
        t.resize(3, 8);
        assert_eq!(t.visible_lines(), vec!["top", "next", ""]);
        assert_eq!(t.scrollback_len(), 0);

        s.resize(0, 0);
        assert_eq!((s.rows(), s.cols()), (1, 1));
        s.feed(b"xyz\r\n\x1b[9;9H!");
        assert_eq!(s.cursor().0, 0);
    }

    #[test]
    fn only_dim_ink_is_kept_of_all_that_a_program_sets_for_its_letters() {
        for (ink, dim) in [
            ("\x1b[2m", true),
            ("\x1b[0;2m", true),
            ("\x1b[2;38;5;248m", true),
            ("\x1b[38;5;2m", false),
            ("\x1b[38;2;2;2;2m", false),
            ("\x1b[48;5;2;1m", false),
            ("\x1b[2m\x1b[m", false),
            ("\x1b[2m\x1b[0;1m", false),
            ("\x1b[2m\x1b[22m", false),
            ("\x1b[2m\x1b7\x1b[m\x1b8", true),
            // How keys arrive, and a list that is longer than what the parser keeps.
            ("\x1b[>4;2m", false),
            ("\x1b[2;1;1;1;1;1;1;1;1;1;1;1;1;1;1;1;22m", false),
        ] {
            let mut screen = VtScreen::new(2, 20, 0);
            screen.feed(format!("> {ink}made up").as_bytes());
            assert_eq!(screen.dim_from(0, 2), dim, "{ink:?}");
            assert!(!screen.dim_from(0, 0) && !screen.dim_from(1, 0));
        }
        // Spaces have no ink. A program can move over them, and one letter in between counts.
        let mut screen = VtScreen::new(1, 20, 0);
        screen.feed(b"\x1b[2mmade\x1b[8Gup\x1b[m");
        assert!(screen.dim_from(0, 0));
        let epoch = screen.screen_epoch();
        screen.feed(b"\x1b[8Gu");
        assert!(!screen.dim_from(0, 0) && screen.screen_epoch() > epoch);
    }

    #[test]
    fn sgr_and_osc_stripped_without_epoch_bump() {
        let mut s = VtScreen::new(2, 20, 0);
        s.feed(b"\x1b[31;1m");
        s.feed(b"\x1b]7501;state=working:app=vapor:msg=YnVpbGRpbmc=\x1b\\");
        s.feed(b"\x1b]0;Window Title\x07");
        assert_eq!(s.screen_epoch, 0);
        assert_eq!(s.visible_lines(), vec!["", ""]);

        s.feed(b"\x1b[32mOK\x1b[0m");
        assert_eq!(s.visible_lines()[0], "OK");
        assert_eq!(s.screen_epoch, 2);
    }

    #[test]
    fn scrollback_hard_cap() {
        let mut s = VtScreen::new(2, 10, 3);
        for i in 0..10 {
            s.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(s.scrollback_len(), 3);
        assert_eq!(s.tail_text(10), "line6\nline7\nline8\nline9");
        assert_eq!(s.tail_text(2), "line8\nline9");
    }

    #[test]
    fn deferred_wrap_behavior() {
        let mut s = VtScreen::new(2, 4, 2);
        s.feed(b"abcd");
        // Should NOT have scrolled or wrapped yet.
        assert_eq!(s.cursor(), (0, 3));
        assert_eq!(s.visible_lines(), vec!["abcd", ""]);

        s.feed(b"e");
        assert_eq!(s.cursor(), (1, 1));
        assert_eq!(s.visible_lines(), vec!["abcd", "e"]);
    }
}
