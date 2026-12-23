#![allow(unexpected_cfgs)]
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::collections::VecDeque;

use crate::osc7501::{StatusFrame, parse_osc_7501_payload};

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
    /// Whether a row can still contain part of a menu from a different size. Only an erase of
    /// the whole row, or scrolling, replaces it.
    stale: Vec<bool>,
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
            stale: vec![false; rows],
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
        let undrawn = cols != self.cols || !self.drawn_since_resize();

        if cols != self.cols {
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
            } else {
                let scrolled = self.grid.remove(0);
                self.push_scrollback(scrolled);
                self.cursor_row = self.cursor_row.saturating_sub(1);
            }
        }
        while self.grid.len() < rows {
            self.grid.push(vec![' '; cols]);
        }
        self.rows = rows;
        self.stale = vec![true; rows];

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
        self.stale
            .iter()
            .rposition(|stale| *stale)
            .map_or(0, |last| last + 1)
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
            ParserState::CharsetDesignate => {
                if byte == 0x1B {
                    self.state = ParserState::Escape;
                } else {
                    self.state = ParserState::Ground;
                }
            }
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
        self.unread_moves += u64::from(matches!(byte, b'8' | b'D' | b'E'));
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
            b'(' | b')' | b'*' | b'+' => {
                self.state = ParserState::CharsetDesignate;
            }
            0x1B => {
                self.state = ParserState::Escape;
            }
            b'c' => {
                self.erase_in_display(3);
                self.cursor_row = 0;
                self.cursor_col = 0;
                self.wrap_pending = false;
                self.synchronized_since = None;
                self.resize_epoch = None;
                self.stale.fill(false);
                self.state = ParserState::Ground;
                return Some(TerminalStatusEvent::FullReset);
            }
            b'M' => {
                self.wrap_pending = false;
                if self.cursor_row == 0 {
                    self.insert_rows(0, 1);
                } else {
                    self.cursor_row -= 1;
                }
                self.state = ParserState::Ground;
            }
            _ => {
                self.state = ParserState::Ground;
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

    /// Whether this control moves or erases something and isn't known here.
    fn is_unread_move(&self, final_byte: u8) -> bool {
        match (self.csi.private_prefix, final_byte) {
            (None, b'r') => {
                let bottom = usize::from(self.csi.param(1));
                self.csi.param(0) > 1 || (1..self.rows).contains(&bottom)
            }
            (None, b'a' | b'e' | b'j' | b'k' | b'u') | (Some(b'?'), b'J' | b'K') => true,
            _ => false,
        }
    }

    fn dispatch_csi(&mut self, final_byte: u8) {
        self.unread_moves += u64::from(self.is_unread_move(final_byte));
        // Private-mode CSI sequences (e.g. ?25h, ?1049h, ?2004h) draw nothing. Mode 2026
        // brackets one redraw, which tells a reader when a frame is whole.
        if let Some(prefix) = self.csi.private_prefix {
            if prefix == b'?'
                && matches!(final_byte, b'h' | b'l')
                && self
                    .csi
                    .params
                    .iter()
                    .take(self.csi.param_count)
                    .any(|param| *param == 2026)
            {
                if final_byte == b'h' {
                    self.synchronized_since.get_or_insert(self.screen_epoch);
                } else {
                    self.synchronized_since = None;
                }
            }
            return;
        }

        let n = usize::from(self.csi.param(0).max(1));
        match final_byte {
            b'A' => {
                self.cursor_row = self.cursor_row.saturating_sub(n);
                self.wrap_pending = false;
            }
            b'B' => {
                self.cursor_row = self.cursor_row.saturating_add(n).min(self.rows - 1);
                self.wrap_pending = false;
            }
            b'C' => {
                self.cursor_col = self.cursor_col.saturating_add(n).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(n);
                self.wrap_pending = false;
            }
            b'E' => {
                self.cursor_row = self.cursor_row.saturating_add(n).min(self.rows - 1);
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            b'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(n);
                self.cursor_col = 0;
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
            b'L' => self.insert_rows(self.cursor_row, n),
            b'M' => self.delete_rows(self.cursor_row, n),
            b'S' => self.delete_rows(0, n),
            b'T' => self.insert_rows(0, n),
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
            b'm' => {
                // SGR attributes stripped cleanly.
            }
            _ => {}
        }
    }

    fn erase_in_display(&mut self, mode: u16) {
        let mut changed = false;
        match mode {
            0 => {
                let first_whole = self.cursor_row + usize::from(self.cursor_col != 0);
                self.stale[first_whole..].fill(false);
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
                    self.stale.fill(false);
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
                self.stale[self.cursor_row] = false;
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

    /// Puts `n` blank rows at `at`. The rows there move down and the last ones are lost.
    fn insert_rows(&mut self, at: usize, n: usize) {
        let n = n.min(self.rows - at);
        self.grid[at..].rotate_right(n);
        self.stale[at..].rotate_right(n);
        self.blank_rows(at..at + n);
    }

    /// Takes `n` rows away at `at`. The rows below move up and blank ones follow them.
    fn delete_rows(&mut self, at: usize, n: usize) {
        let n = n.min(self.rows - at);
        self.grid[at..].rotate_left(n);
        self.stale[at..].rotate_left(n);
        self.blank_rows(self.rows - n..self.rows);
    }

    fn blank_rows(&mut self, rows: std::ops::Range<usize>) {
        self.stale[rows.clone()].fill(false);
        for row in &mut self.grid[rows] {
            row.fill(' ');
        }
        self.bump_epoch();
    }

    fn put_char(&mut self, ch: char) {
        self.last_char = Some(ch);
        if self.wrap_pending {
            self.wrap_pending = false;
            self.cursor_col = 0;
            self.line_feed();
        }

        let cell = &mut self.grid[self.cursor_row][self.cursor_col];
        if *cell != ch {
            *cell = ch;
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
        if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        } else {
            self.grid.rotate_left(1);
            self.stale.rotate_left(1);
            self.stale[self.rows - 1] = false;
            let bottom = &mut self.grid[self.rows - 1];
            if self.max_scrollback == 0 {
                bottom.fill(' ');
            } else {
                let mut blank = if self.scrollback.len() == self.max_scrollback {
                    self.scrollback.pop_front().expect("full scrollback")
                } else {
                    Vec::new()
                };
                // Scrollback rows may still have the width that preceded a resize.
                blank.clear();
                blank.resize(self.cols, ' ');
                self.scrollback.push_back(std::mem::replace(bottom, blank));
            }
            self.bump_epoch();
        }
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

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn assert_invariants(screen: &VtScreen, rows: usize, cols: usize, max_scrollback: usize) {
        assert_eq!(screen.rows(), rows);
        assert_eq!(screen.cols(), cols);
        assert_eq!(screen.grid().len(), rows);
        assert_eq!(screen.stale.len(), rows);
        for row in screen.grid() {
            assert_eq!(row.len(), cols);
        }
        assert!(screen.scrollback_len() <= max_scrollback);
        let (r, c) = screen.cursor();
        assert!(r < rows);
        assert!(c < cols);
    }

    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_arbitrary_byte_feed_invariants() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 1;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        let bytes: [u8; 2] = kani::any();
        let prev_epoch = screen.screen_epoch;
        screen.feed(&bytes);
        kani::cover!(
            screen.screen_epoch > prev_epoch,
            "byte input advances epoch"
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
        let p1: u16 = kani::any();
        let final_idx: u8 = kani::any();
        kani::assume(final_idx < 13);
        let final_byte = [
            b'A', b'B', b'C', b'D', b'E', b'F', b'G', b'd', b'H', b'f', b'J', b'K', b'm',
        ][usize::from(final_idx)];

        screen.csi.reset();
        screen.csi.params[0] = p0;
        screen.csi.params[1] = p1;
        screen.csi.param_count = 2;

        let prev_epoch = screen.screen_epoch;
        screen.dispatch_csi(final_byte);
        kani::cover!(
            final_byte == b'H' && screen.cursor() == (1, 2),
            "cursor reaches corner"
        );
        kani::cover!(final_byte == b'J' && p0 == 2, "full display erase command");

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

    #[test]
    fn a_row_from_another_size_stays_marked_where_it_moves_to() {
        let mut s = VtScreen::new(3, 10, 0);
        s.feed(b"first\r\nsecond\r\nthird");
        s.resize(3, 12);
        s.feed(b"\x1b[2;1H\x1b[2K");
        assert_eq!(s.stale, [true, false, true]);
        s.feed(b"\x1b[1;1H\x1bM");
        assert_eq!(s.stale, [false, true, false]);
        s.feed(b"\x1b[M");
        assert_eq!(s.stale, [true, false, false]);
        s.feed(b"\x1b[S");
        assert_eq!(s.stale_rows(), 0);
    }

    #[test]
    fn a_control_that_moves_something_and_isnt_known_is_counted() {
        for (bytes, unread) in [
            // Part of the screen scrolls, the cursor goes back, and parts are erased.
            ("\x1b[2;3r", 1),
            ("\x1b[;2r", 1),
            ("\x1b7one\x1b8two\x1b[s\x1b[u", 2),
            ("\x1bD\x1bE\x1b[3a\x1b[?2J\x1b[?K", 5),
            // The whole screen scrolls, and these belong to the keyboard, colours, and modes.
            (
                "\x1b[r\x1b[1;3r\x1b[1;24r\x1b[>1u\x1b[<u\x1b[?u\x1b[1m\x1b[?25l\x1b[6n",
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
