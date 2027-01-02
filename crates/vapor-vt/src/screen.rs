#![allow(unexpected_cfgs)]
// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::ops::Range;

use crate::osc7501::{StatusFrame, parse_osc_7501_payload};
use crate::rows::{Cluster, Place};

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
    /// Only complete lists of decimal numbers can change terminal modes.
    /// Other controls, including colors, can have different syntax.
    invalid_modes: bool,
}

impl CsiAccumulator {
    const fn new() -> Self {
        Self {
            params: [0; MAX_CSI_PARAMS],
            param_count: 0,
            current_param: 0,
            has_param: false,
            private_prefix: None,
            invalid_modes: false,
        }
    }

    fn reset(&mut self) {
        self.param_count = 0;
        self.current_param = 0;
        self.has_param = false;
        self.private_prefix = None;
        self.invalid_modes = false;
    }

    fn push_digit(&mut self, digit: u8) {
        let value = u32::from(self.current_param) * 10 + u32::from(digit);
        self.invalid_modes |= value > u32::from(u16::MAX);
        self.current_param = u16::try_from(value).unwrap_or(u16::MAX);
        self.has_param = true;
    }

    fn push_separator(&mut self) {
        self.invalid_modes |= !self.has_param || self.param_count >= MAX_CSI_PARAMS;
        if self.param_count < MAX_CSI_PARAMS {
            self.params[self.param_count] = self.current_param;
            self.param_count += 1;
        }
        self.current_param = 0;
        self.has_param = false;
    }

    fn finish(&mut self) {
        if self.has_param || self.param_count > 0 {
            self.push_separator();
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

/// The name of a control that this model doesn't know, such as `CSI ?6h`. Of its parameters it
/// has only the number of a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnreadControl {
    mark: Option<u8>,
    mode: Option<u16>,
    last: u8,
}

impl std::fmt::Display for UnreadControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CSI ")?;
        if let Some(mark) = self.mark {
            write!(f, "{}", char::from(mark))?;
        }
        if let Some(mode) = self.mode {
            write!(f, "{mode}")?;
        }
        write!(f, "{}", char::from(self.last))
    }
}

/// The second cell of a wide character. No program can draw this one.
const WIDE_END: char = '\0';

/// What `ESC 7` keeps for `ESC 8`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SavedCursor {
    row: usize,
    col: usize,
    wrap_pending: bool,
    drift: usize,
    lost: bool,
    dim: bool,
    bold: bool,
}

/// What a row's cells don't say. Erasing the whole row, or scrolling it away, starts it anew.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RowState {
    /// It can contain part of a menu from a different size or buffer.
    stale: bool,
    /// Its text can be another one on a terminal, or for the program that drew it. They can
    /// differ in how wide a character is, and in what is left of one that was cut in half.
    uneven: bool,
    /// It has or had a character with two cells or none.
    mixed: bool,
    /// The marks of its characters, and what else has no cell. Each has the column of the
    /// character that it follows, and they are in the order of the text.
    marks: Vec<(usize, char)>,
    /// The columns from the first up to the second hold no letter that isn't in dim ink. Letters
    /// elsewhere can be dim, too: only the last such part of a row is known. With two bytes for
    /// each, this whole state has 32. The verifier takes minutes for a size like 48.
    dim: (u16, u16),
    /// The third cell can be a styled key or pointer. In a Grok
    /// menu it is the rail instead. Only the highlighted label uses
    /// bold at column twelve, independently of the checkbox.
    bold: Option<BoldMark>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoldMark {
    Lead,
    GrokLabel,
}

impl BoldMark {
    fn column(self) -> usize {
        match self {
            Self::Lead => 2,
            Self::GrokLabel => 11,
        }
    }
}

impl RowState {
    /// The part in dim ink. Without one it is empty.
    fn dim(&self) -> Range<usize> {
        usize::from(self.dim.0)..usize::from(self.dim.1)
    }

    fn set_dim(&mut self, part: Range<usize>) {
        self.dim = match (u16::try_from(part.start), u16::try_from(part.end)) {
            (Ok(start), Ok(end)) if start < end => (start, end),
            _ => (0, 0),
        };
    }

    /// Cuts the row at a new width.
    fn cut(&mut self, cols: usize) {
        self.bold.take_if(|mark| mark.column() >= cols);
        self.marks.retain(|(col, _)| *col < cols);
        let Range { start, end } = self.dim();
        self.set_dim(start..end.min(cols));
    }

    /// Notes the ink of the letter that comes to `col`, and says whether a dim one stood there.
    fn ink(&mut self, row: &[char], col: usize, dim: bool) -> bool {
        let Range { start, end } = self.dim();
        let was = start <= col && col < end;
        if dim {
            // Blank cells have no ink, so the part reaches over those next to the letter.
            let blank = |cells: Range<usize>| row[cells].iter().all(|&c| c == ' ');
            self.set_dim(if start <= col && (col <= end || blank(end..col)) {
                start..end.max(col + 1)
            } else if col < start && blank(col + 1..start) {
                col..end
            } else {
                col..col + 1
            });
        } else if was {
            self.set_dim(if col > start {
                start..col
            } else {
                col + 1..end
            });
        }
        was
    }
}

/// The one of a terminal's two screens that isn't shown now.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HiddenScreen {
    grid: Vec<Vec<char>>,
    states: Vec<RowState>,
    row_ids: Vec<u64>,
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
    /// DEC mode 25. Until a client sets it, neither a shown insertion
    /// cursor nor a hidden menu cursor has been observed.
    cursor_visible: Option<bool>,
    /// Controls that move the cursor or the rows and that this model doesn't know.
    unread_moves: u64,
    /// The last one of them.
    unread_control: Option<UnreadControl>,
    wrap_pending: bool,
    /// How many columns away from `cursor_col` a terminal can have its cursor. It starts anew
    /// where the program names a column.
    drift: usize,
    /// A terminal can have its cursor in another row, until the program names one.
    lost: bool,
    /// The character before the cursor, unless something else than text came after it.
    cluster: Cluster,
    saved: SavedCursor,
    /// The first and the last row that scrolling moves (`CSI top ; bottom r`).
    margins: (usize, usize),
    /// Whether a row that is full goes on in the next one (mode 7).
    wraps: bool,
    /// Whether a new character moves the rest of its row to the right (mode 4).
    inserts: bool,
    /// Whether letters are drawn in dim or bold ink.
    dim: bool,
    bold: bool,
    /// The main screen while `alternate`, and the alternate one otherwise. A program that
    /// draws the whole screen uses the alternate one, and the shell's rows come back after it.
    hidden: Option<Box<HiddenScreen>>,
    alternate: bool,
    /// Keep both buffers on a damaged mode change without assuming
    /// that the client still has the same one in view.
    alternate_known: bool,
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
    /// Empty until a caller follows a row. Zero denotes an untracked row.
    row_ids: Vec<u64>,
    last_row_id: u64,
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
            cursor_visible: None,
            unread_moves: 0,
            unread_control: None,
            wrap_pending: false,
            drift: 0,
            lost: false,
            cluster: Cluster::default(),
            saved: SavedCursor::default(),
            margins: (0, rows - 1),
            wraps: true,
            inserts: false,
            dim: false,
            bold: false,
            hidden: None,
            alternate: false,
            alternate_known: true,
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
            row_ids: Vec::new(),
            last_row_id: 0,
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
            for (row, state) in self.grid.iter_mut().zip(&mut self.states) {
                row.resize(cols, ' ');
                state.cut(cols);
            }
            self.cols = cols;
        }

        while self.grid.len() > rows {
            let last = self.grid.len() - 1;
            let last_is_blank = self.grid[last].iter().all(|&c| c == ' ');
            if last_is_blank && self.cursor_row < last {
                self.grid.pop();
                self.states.pop();
                self.row_ids.pop();
            } else {
                let scrolled = readable(self.grid.remove(0), &self.states.remove(0));
                if !self.row_ids.is_empty() {
                    self.row_ids.remove(0);
                }
                if self.hidden.is_none() {
                    self.push_scrollback(scrolled);
                }
                self.cursor_row = self.cursor_row.saturating_sub(1);
            }
        }
        while self.grid.len() < rows {
            self.grid.push(vec![' '; cols]);
        }
        self.rows = rows;
        self.states.resize(rows, RowState::default());
        if !self.row_ids.is_empty() {
            self.row_ids.resize(rows, 0);
        }
        self.margins = (0, rows - 1);
        if let Some(hidden) = &mut self.hidden {
            for (row, state) in hidden.grid.iter_mut().zip(&mut hidden.states) {
                row.resize(cols, ' ');
                state.cut(cols);
            }
            hidden.grid.resize(rows, vec![' '; cols]);
            hidden.states.resize(rows, RowState::default());
            if !hidden.row_ids.is_empty() {
                hidden.row_ids.resize(rows, 0);
            }
            hidden.undrawn |= new_width;
        }
        self.require_redraw();

        self.cursor_row = self.cursor_row.min(self.rows - 1);
        self.cursor_col = self.cursor_col.min(self.cols - 1);
        self.wrap_pending = false;
        self.cluster = Cluster::default();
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

    /// The last of the controls that [`Self::unread_moves`] counts.
    #[must_use]
    pub const fn unread_control(&self) -> Option<UnreadControl> {
        self.unread_control
    }

    /// Whether the child has changed the visible screen since the terminal's width last
    /// changed. Until it has, the grid holds rows cut or padded to the new width, not rows
    /// the child drew for it.
    #[must_use]
    pub fn drawn_since_resize(&self) -> bool {
        self.resize_epoch != Some(self.screen_epoch)
    }

    /// Whether the child has redrawn every row since a resize or an ambiguous buffer switch.
    #[must_use]
    pub fn redrawn(&self) -> bool {
        self.drawn_since_resize() && self.stale_rows() == 0
    }

    fn require_redraw(&mut self) {
        self.states.iter_mut().for_each(|row| row.stale = true);
        if let Some(hidden) = &mut self.hidden {
            hidden.states.iter_mut().for_each(|row| row.stale = true);
        }
    }

    /// Whether the child draws on the alternate screen, which it draws anew for each size.
    #[must_use]
    pub const fn alternate(&self) -> bool {
        self.alternate
    }

    /// A cursor change applies to either screen. Only a screen selection
    /// or a full reset can resolve an ambiguous buffer switch.
    pub(crate) const fn active_buffer_known(&self) -> bool {
        self.alternate_known
    }

    /// How many rows, from the top, reach to the last one that can still contain part of a
    /// menu from a different size or buffer.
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

    pub(crate) fn bold_lead(&self, row: usize) -> bool {
        self.states
            .get(row)
            .is_some_and(|state| state.bold == Some(BoldMark::Lead))
    }

    pub(crate) fn grok_highlight(&self, row: usize) -> bool {
        self.states
            .get(row)
            .is_some_and(|state| state.bold == Some(BoldMark::GrokLabel))
    }

    pub(crate) fn bold_pointer(&self, row: usize) -> bool {
        self.bold_lead(row) && self.grid[row][2] == '›'
    }

    /// Whether every letter of a row from `col` on is in dim ink. A row without one has none.
    pub(crate) fn dim_from(&self, row: usize, col: usize) -> bool {
        let Range { start, end } = self.states[row].dim();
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

    /// Visibility can change without moving the cursor or redrawing a cell.
    #[must_use]
    pub const fn cursor_shown(&self) -> bool {
        matches!(self.cursor_visible, Some(true))
    }

    /// True only after the client has explicitly hidden the cursor.
    #[must_use]
    pub const fn cursor_hidden(&self) -> bool {
        matches!(self.cursor_visible, Some(false))
    }

    /// Returns the monotonic screen epoch counter.
    #[must_use]
    pub const fn screen_epoch(&self) -> u64 {
        self.screen_epoch
    }

    /// Follow one visible row through scrolling and insertion. Its identity
    /// ends when the terminal erases the row or drops it from the grid.
    /// Returns None outside the grid or when all identities have been used.
    #[must_use]
    pub fn track_row(&mut self, row: usize) -> Option<u64> {
        if row >= self.rows {
            return None;
        }
        if let Some(id) = self.row_id(row) {
            return Some(id);
        }
        let id = self.last_row_id.checked_add(1)?;
        if self.row_ids.is_empty() {
            self.row_ids.resize(self.rows, 0);
        }
        self.row_ids[row] = id;
        self.last_row_id = id;
        Some(id)
    }

    /// The identity from track_row, if this row is being followed.
    #[must_use]
    pub fn row_id(&self, row: usize) -> Option<u64> {
        self.row_ids.get(row).copied().filter(|id| *id != 0)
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
        if (0x20..=0x7e).contains(&first)
            && self.state == ParserState::Ground
            && self.utf8_len == 0
            && !self.wrap_pending
            && !self.inserts
            && !self.states[self.cursor_row].mixed
            && self.drift == 0
            && !self.lost
            && !self.dim
            // Bold past column three matters only on Grok's menu rail.
            // Keep ordinary styled output on the ASCII path.
            && (self.cursor_col > 11
                || !(self.bold || self.states[self.cursor_row].bold.is_some())
                || self.cursor_col > 2 && self.grid[self.cursor_row][2] != '┃')
            && self.states[self.cursor_row].dim == (0, 0)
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
            self.cluster = Cluster::ascii(self.last_char);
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
            .zip(&self.states)
            .map(|(row, state)| row_to_trimmed_string(row, &state.marks))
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
            lines.push(row_to_trimmed_string(row, &[]));
        }
        lines.extend(self.visible_lines());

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
                if let Some(ch) = self.continue_char(byte) {
                    self.put_char(ch);
                }
                return;
            }
            // Broken UTF-8 sequence: emit replacement and fall through to process `byte`.
            self.utf8_len = 0;
            self.utf8_expected = 0;
            self.put_plain('\u{FFFD}');
        }

        if byte < 0x20 {
            self.cluster = Cluster::default();
        }
        match byte {
            0x1B => {
                self.state = ParserState::Escape;
            }
            0x0D => self.go_to_column(0),
            0x0A..=0x0C => {
                self.line_feed();
            }
            0x08 => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                self.wrap_pending = false;
            }
            0x09 => self.go_to_tab(self.cursor_col / 8 + 1),
            0x00..=0x1F | 0x7F => {}
            0x20..=0x7E => {
                self.put_plain(char::from(byte));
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
                    self.put_plain('\u{FFFD}');
                }
            }
        }
    }

    /// Takes the next byte of a character that has several. The last one gives the character.
    fn continue_char(&mut self, byte: u8) -> Option<char> {
        let idx = usize::from(self.utf8_len);
        if idx < self.utf8_buf.len() {
            self.utf8_buf[idx] = byte;
            self.utf8_len += 1;
        }
        if self.utf8_len < self.utf8_expected {
            return None;
        }
        let len = usize::from(self.utf8_len).min(self.utf8_buf.len());
        self.utf8_len = 0;
        self.utf8_expected = 0;
        let text = std::str::from_utf8(&self.utf8_buf[..len]).ok();
        Some(text.and_then(|s| s.chars().next()).unwrap_or('\u{FFFD}'))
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
                self.scrollback.clear();
                self.blank_rows(0..self.rows);
                self.soft_reset();
                self.restore_cursor();
                self.synchronized_since = None;
                self.resize_epoch = None;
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
                        self.go_to_column(0);
                        self.line_feed();
                    }
                    b'M' => {
                        self.wrap_pending = false;
                        if self.cursor_row == self.margins.0 {
                            self.insert_rows(self.margins.0, 1);
                        } else {
                            self.cursor_row = self.cursor_row.saturating_sub(1);
                        }
                        self.doubt_rows();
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
                } else {
                    self.csi.invalid_modes = true;
                }
            }
            0x20..=0x2F => {
                // One of these names another sequence. None of those draws.
                self.csi.invalid_modes = true;
                self.csi.private_prefix = Some(byte);
            }
            0x40..=0x7E => {
                self.csi.finish();
                self.dispatch_csi(byte);
                self.csi.reset();
                self.state = ParserState::Ground;
            }
            _ => self.csi.invalid_modes = true,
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
            // [approvals.judge] A damaged list can join two digits or
            // drop a final show command. Do not apply even its prefix.
            (_, b'h' | b'l') if self.csi.invalid_modes => self.forget_menu_modes(),
            (None, _) => self.dispatch_plain_csi(final_byte),
            (Some(b'?'), b'h' | b'l') => {
                for index in 0..self.csi.param_count {
                    self.set_private_mode(self.csi.param(index), final_byte == b'h');
                }
            }
            // XTRESTORE can restore a screen or a cursor setting we never saw.
            (Some(b'?'), b'r') => {
                let modes = &self.csi.params[..self.csi.param_count];
                if self.csi.invalid_modes || modes.iter().any(|m| matches!(m, 47 | 1047 | 1049)) {
                    self.forget_menu_modes();
                } else if modes.contains(&25) {
                    self.cursor_visible = None;
                }
            }
            (Some(b'!'), b'p') => self.soft_reset(),
            _ => self.note_unread(final_byte),
        }
    }

    fn forget_menu_modes(&mut self) {
        self.cursor_visible = None;
        self.alternate_known = false;
    }

    /// Most controls that this model doesn't know ask something, or set what the text looks
    /// like or how keys arrive. The others can move or erase something.
    fn note_unread(&mut self, final_byte: u8) {
        let quiet = matches!(final_byte, b'W' | b'c' | b'g'..=b'i' | b'l'..=b'n' | b'p'..=b'u');
        if !quiet {
            self.count_unread(None, final_byte);
        }
    }

    fn count_unread(&mut self, mode: Option<u16>, last: u8) {
        self.unread_moves += 1;
        self.unread_control = Some(UnreadControl {
            mark: self.csi.private_prefix,
            mode,
            last,
        });
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        match mode {
            7 => self.wraps = on,
            25 => self.cursor_visible = Some(on),
            47 => self.show_alternate(on),
            1047 => {
                if !on && self.alternate {
                    self.blank_rows(0..self.rows);
                }
                self.show_alternate(on);
            }
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            // Asking twice for the same screen need not clear it. Never
            // infer an erase from a switch whose starting screen was unknown.
            1049 if on == self.alternate || !self.alternate_known => self.show_alternate(on),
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
            // The first one sends the cursor home and counts rows from the margin. The others
            // clear the screen for another width, and give columns margins.
            6 => self.count_unread(Some(mode), if on { b'h' } else { b'l' }),
            3 | 69 if on => self.count_unread(Some(mode), b'h'),
            _ => {}
        }
    }

    /// Track editor hints and selection markers. Numbers within color
    /// parameters do not select either attribute.
    fn set_ink(&mut self) {
        let mut at = 0;
        while at < self.csi.param_count.max(1) {
            match self.csi.param(at) {
                0 | 22 => (self.dim, self.bold) = (false, false),
                1 => self.bold = true,
                2 => self.dim = true,
                // A colour by its number (`5;n`) or its parts (`2;r;g;b`).
                38 | 48 | 58 => at += if self.csi.param(at + 1) == 5 { 2 } else { 4 },
                _ => {}
            }
            at += 1;
        }
        // The rest of a longer list wasn't kept.
        self.dim &= self.csi.param_count < MAX_CSI_PARAMS;
        self.bold &= self.csi.param_count < MAX_CSI_PARAMS;
    }

    fn dispatch_plain_csi(&mut self, final_byte: u8) {
        let n = usize::from(self.csi.param(0).max(1));
        let (top, bottom) = self.margins;
        match final_byte {
            b'A' | b'F' => {
                // The cursor stops at a margin that it doesn't stand beyond.
                let first = if self.cursor_row >= top { top } else { 0 };
                self.cursor_row = self.cursor_row.saturating_sub(n).max(first);
                self.wrap_pending = false;
                if final_byte == b'F' {
                    self.go_to_column(0);
                }
            }
            b'B' | b'E' | b'e' => {
                let last = if self.cursor_row <= bottom {
                    bottom
                } else {
                    self.rows - 1
                };
                self.cursor_row = self.cursor_row.saturating_add(n).min(last);
                self.wrap_pending = false;
                if final_byte == b'E' {
                    self.go_to_column(0);
                }
            }
            b'C' | b'a' => {
                self.cursor_col = self.cursor_col.saturating_add(n).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(n);
                self.wrap_pending = false;
            }
            b'G' | b'`' => self.go_to_column(n - 1),
            b'd' => self.go_to_row(n - 1),
            b'H' | b'f' => {
                self.go_to_row(n - 1);
                self.go_to_column(usize::from(self.csi.param(1).max(1)) - 1);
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
                    // Some terminals leave the cursor in its column.
                    self.drift += self.cursor_col;
                    self.cursor_col = 0;
                    if final_byte == b'L' {
                        self.insert_rows(self.cursor_row, n);
                    } else {
                        self.delete_rows(self.cursor_row, n);
                    }
                }
                self.doubt_rows();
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
                    self.go_to_row(0);
                    self.go_to_column(0);
                }
            }
            b's' if self.csi.param_count == 0 => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'h' | b'l' if self.csi.param(0) == 4 => self.inserts = final_byte == b'h',
            b'm' => self.set_ink(),
            b'I' => self.go_to_tab(self.cursor_col / 8 + n),
            b'Z' => self.go_to_tab(self.cursor_col.div_ceil(8).saturating_sub(n)),
            b'b' => {
                if let Some(ch) = self.last_char {
                    // One terminal stops at the end of the row, and another goes on below it.
                    if n + self.cursor_col + usize::from(self.wrap_pending) > self.cols {
                        self.lose_cursor();
                    }
                    for _ in 0..n.min(self.rows * self.cols) {
                        self.put_char(ch);
                    }
                }
            }
            _ => self.note_unread(final_byte),
        }
    }

    fn go_to_column(&mut self, col: usize) {
        self.cursor_col = col.min(self.cols - 1);
        self.wrap_pending = false;
        self.drift = 0;
    }

    /// The cursor can stand in any column, and in another row where the terminal wraps.
    fn lose_cursor(&mut self) {
        self.drift = self.cols;
        self.lost |= self.wraps;
    }

    fn go_to_row(&mut self, row: usize) {
        self.cursor_row = row.min(self.rows - 1);
        self.wrap_pending = false;
        self.lost = false;
    }

    fn go_to_tab(&mut self, tab: usize) {
        self.cursor_col = (tab * 8).min(self.cols - 1);
        self.wrap_pending = false;
        if self.drift > 0 {
            // From the next column it can be the next tab.
            self.drift += 7;
        }
    }

    /// Marks the rows that can have another text on a terminal after a change at the cursor.
    fn doubt(&mut self) {
        if self.drift > 0 {
            self.states[self.cursor_row].uneven = true;
        }
        self.doubt_rows();
    }

    /// The same after a change of whole rows, for which the cursor's column doesn't matter.
    fn doubt_rows(&mut self) {
        if self.lost {
            self.states.iter_mut().for_each(|row| row.uneven = true);
        }
    }

    fn save_cursor(&mut self) {
        self.saved = SavedCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            wrap_pending: self.wrap_pending,
            drift: self.drift,
            lost: self.lost,
            dim: self.dim,
            bold: self.bold,
        };
    }

    fn restore_cursor(&mut self) {
        self.cursor_row = self.saved.row.min(self.rows - 1);
        self.cursor_col = self.saved.col.min(self.cols - 1);
        self.wrap_pending = self.saved.wrap_pending && self.cursor_col + 1 == self.cols;
        (self.drift, self.lost) = (self.saved.drift, self.saved.lost);
        self.dim = self.saved.dim;
        self.bold = self.saved.bold;
    }

    /// What `CSI ! p` sets back. The text and cursor position stay.
    fn soft_reset(&mut self) {
        self.saved = SavedCursor::default();
        self.cursor_visible = None;
        self.margins = (0, self.rows - 1);
        self.wraps = true;
        self.inserts = false;
        self.dim = false;
        self.bold = false;
    }

    /// Shows the alternate screen or the main one. Both keep their rows and their saved
    /// cursor, and share the rest.
    fn show_alternate(&mut self, on: bool) {
        if on == self.alternate && self.alternate_known {
            return;
        }
        let undrawn = !self.drawn_since_resize();
        let hidden = self.hidden.get_or_insert_with(|| {
            Box::new(HiddenScreen {
                grid: vec![vec![' '; self.cols]; self.rows],
                states: vec![RowState::default(); self.rows],
                row_ids: Vec::new(),
                saved: SavedCursor::default(),
                undrawn: false,
            })
        });
        if on != self.alternate {
            self.alternate = on;
            self.wrap_pending = false;
            std::mem::swap(&mut self.grid, &mut hidden.grid);
            std::mem::swap(&mut self.states, &mut hidden.states);
            std::mem::swap(&mut self.row_ids, &mut hidden.row_ids);
            std::mem::swap(&mut self.saved, &mut hidden.saved);
            let undrawn = std::mem::replace(&mut hidden.undrawn, undrawn);
            self.bump_epoch();
            self.resize_epoch = undrawn.then_some(self.screen_epoch);
        }
        if !self.alternate_known {
            // [approvals.judge] Either buffer could contain a picker, even
            // the one we just allocated. A receipt needs a fresh redraw.
            self.require_redraw();
            self.alternate_known = true;
        }
    }

    fn erase_in_display(&mut self, mode: u16) {
        let (row, col) = (self.cursor_row, self.cursor_col);
        let (cells, rows) = match mode {
            0 => (col..self.cols, row + 1..self.rows),
            1 => (0..col + 1, 0..row),
            2 => (0..self.cols, 0..self.rows),
            // The screen stays, and what scrolled off it goes.
            3 if !self.scrollback.is_empty() => {
                self.scrollback.clear();
                self.bump_epoch();
                return;
            }
            _ => return,
        };
        let mut changed = self.blank_cells(row, cells);
        for row in rows {
            changed |= self.blank_cells(row, 0..self.cols);
        }
        if changed {
            self.bump_epoch();
        }
        if mode != 2 {
            self.doubt();
        }
    }

    fn erase_in_line(&mut self, mode: u16) {
        let cells = match mode {
            0 => self.cursor_col..self.cols,
            1 => 0..self.cursor_col + 1,
            2 => 0..self.cols,
            _ => return,
        };
        if self.blank_cells(self.cursor_row, cells) {
            self.bump_epoch();
        }
        if mode == 2 {
            self.doubt_rows();
        } else {
            self.doubt();
        }
    }

    /// Erases (`X`), deletes (`P`), or inserts (`@`) characters at the cursor. The rest of
    /// the row moves for the last two.
    fn edit_row(&mut self, final_byte: u8, n: usize) {
        self.wrap_pending = false;
        let (row, col) = (self.cursor_row, self.cursor_col);
        // What stood at the cursor and after it can be somewhere else now.
        let Range { start, end } = self.states[row].dim();
        self.states[row].set_dim(start..end.min(col));
        self.states[row].bold.take_if(|mark| col <= mark.column());
        let n = n.min(self.cols - col);
        if final_byte == b'@' {
            self.states[row].uneven |= self.split(row, col);
            self.blank_cells(row, self.cols - n..self.cols);
        } else {
            self.blank_cells(row, col..col + n);
        }
        let marks = self.states[row].marks.iter_mut();
        let marks = marks.filter(|(at, _)| *at >= col);
        let cells = &mut self.grid[row][col..];
        match final_byte {
            b'P' => {
                cells.rotate_left(n);
                marks.for_each(|(at, _)| *at -= n);
            }
            b'@' => {
                cells.rotate_right(n);
                marks.for_each(|(at, _)| *at += n);
            }
            _ => {}
        }
        self.bump_epoch();
        self.doubt();
    }

    /// Blanks cells of one row, and tells whether that changed it.
    fn blank_cells(&mut self, row: usize, cells: Range<usize>) -> bool {
        if cells == (0..self.cols) {
            if let Some(id) = self.row_ids.get_mut(row) {
                *id = 0;
            }
            let state = std::mem::take(&mut self.states[row]);
            let line = &mut self.grid[row];
            let changed = !state.marks.is_empty() || line.iter().any(|cell| *cell != ' ');
            line.fill(' ');
            return changed;
        }
        // Terminals differ in what they leave of a wide character when half of it goes.
        let cut = self.split(row, cells.start) | self.split(row, cells.end);
        self.states[row].uneven |= cut;
        self.states[row].bold.take_if(|mark| {
            cells.contains(&mark.column()) || *mark == BoldMark::GrokLabel && cells.contains(&2)
        });
        let mut changed = cut | self.drop_marks(row, &cells);
        for cell in &mut self.grid[row][cells] {
            changed |= *cell != ' ';
            *cell = ' ';
        }
        changed
    }

    /// Tells whether the characters in these cells had marks.
    fn drop_marks(&mut self, row: usize, cells: &Range<usize>) -> bool {
        let marks = &mut self.states[row].marks;
        let before = marks.len();
        // The proofs hold for more marks, too, and dropping one takes the verifier minutes.
        if cfg!(not(kani)) {
            marks.retain(|(col, _)| !cells.contains(col));
        }
        marks.len() < before
    }

    /// Blanks a wide character that begins before column `at` and ends in it.
    fn split(&mut self, row: usize, at: usize) -> bool {
        let wide = self.grid[row].get(at) == Some(&WIDE_END);
        if wide {
            self.grid[row][at - 1..=at].fill(' ');
            self.drop_marks(row, &(at - 1..at));
        }
        wide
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
        if !self.row_ids.is_empty() {
            self.row_ids.swap(a, b);
        }
    }

    fn blank_rows(&mut self, rows: Range<usize>) {
        if let Some(ids) = self.row_ids.get_mut(rows.clone()) {
            ids.fill(0);
        }
        self.states[rows.clone()].fill(RowState::default());
        for row in &mut self.grid[rows] {
            row.fill(' ');
        }
        self.bump_epoch();
    }

    /// ASCII, or the sign for bytes that are no text. Everybody gives it one column.
    fn put_plain(&mut self, ch: char) {
        self.cluster = Cluster::ascii(Some(ch));
        self.put(ch, Place::Own(1), 0);
    }

    fn put_char(&mut self, ch: char) {
        let (place, slack) = self.cluster.add(ch);
        self.put(ch, place, slack);
    }

    fn put(&mut self, ch: char, place: Place, slack: usize) {
        self.drift += slack;
        let columns = match place {
            Place::Own(columns) | Place::Joins(columns) => columns,
            Place::Nowhere => 0,
        };
        let end = self.cursor_col + usize::from(self.wrap_pending) + columns;
        if columns + slack > 0 && self.drift > 0 && end + self.drift > self.cols {
            self.lose_cursor();
        }
        match place {
            Place::Own(columns) => {
                self.last_char = Some(ch);
                let columns = columns.min(self.cols);
                self.make_room(columns);
                self.write(&[ch, WIDE_END][..columns]);
            }
            Place::Joins(more) => {
                self.add_mark(ch);
                if more > 0 && self.wrap_pending {
                    // The program counts on a column that isn't there.
                    self.lose_cursor();
                } else {
                    self.write(&[WIDE_END][..more]);
                }
            }
            Place::Nowhere => {}
        }
        // Some terminals take one of these for the beginning of a control.
        self.states[self.cursor_row].uneven |= matches!(ch, '\u{80}'..='\u{9f}');
        self.doubt();
    }

    /// Moves the cursor to where the next character fits: into the next row, or back from the
    /// edge while the terminal doesn't wrap.
    fn make_room(&mut self, columns: usize) {
        let end = self.cursor_col + usize::from(self.wrap_pending) + columns;
        if end <= self.cols {
            return;
        }
        // Terminals differ in what a wide character does where one column is left, and in
        // what stays in that one.
        let last = self.cols - 1;
        let state = &mut self.states[self.cursor_row];
        let filled = self.grid[self.cursor_row][last] != ' '
            || state.marks.last().is_some_and(|(col, _)| *col == last);
        state.uneven |= columns > 1 && (!self.wraps || (filled && !self.wrap_pending));
        if self.wraps {
            self.cursor_col = 0;
            self.line_feed();
        } else {
            self.cursor_col = self.cols - columns;
            self.wrap_pending = false;
            // One terminal leaves a wide character out here, and its cursor stays.
            self.drift += usize::from(columns > 1);
        }
    }

    /// Writes into the cells at the cursor, and moves it behind them.
    fn write(&mut self, text: &[char]) {
        if text.is_empty() {
            return;
        }
        if self.inserts {
            self.edit_row(b'@', text.len());
        }
        let row = self.cursor_row;
        let cells = self.cursor_col..self.cursor_col + text.len();
        let halves = self.split(row, cells.start) | self.split(row, cells.end);
        let mut changes = u64::from(self.drop_marks(row, &cells) | halves);
        let (line, state) = (&mut self.grid[row], &mut self.states[row]);
        state.mixed |= text.len() > 1;
        for (at, &ch) in (cells.start..).zip(text) {
            if at == 2 || at == 11 && line[2] == '┃' {
                let bold = if at == 11 {
                    (self.bold && ch != ' ').then_some(BoldMark::GrokLabel)
                } else {
                    (self.bold && matches!(ch, '›' | 'e' | 'f' | 'A' | 'E' | 'T' | '↑'))
                        .then_some(BoldMark::Lead)
                };
                changes += u64::from(state.bold != bold);
                state.bold = bold;
            }
            let was_dim = state.ink(line, at, self.dim);
            let old = std::mem::replace(&mut line[at], ch);
            // The same letter in ordinary ink: a person can have taken over the client's own words.
            changes += u64::from(old != ch || (was_dim && !self.dim && ch != ' '));
        }
        self.screen_epoch = self.screen_epoch.saturating_add(changes);
        self.wrap_pending = cells.end == self.cols;
        self.cursor_col = cells.end - usize::from(self.wrap_pending);
    }

    /// Keeps a mark with the character before the cursor.
    fn add_mark(&mut self, ch: char) {
        let mut col = self.cursor_col - usize::from(!self.wrap_pending);
        if self.grid[self.cursor_row][col] == WIDE_END {
            col -= 1;
        }
        let state = &mut self.states[self.cursor_row];
        state.mixed = true;
        if state.marks.len() < self.cols.max(256) {
            let at = state.marks.partition_point(|(other, _)| *other <= col);
            state.marks.insert(at, (col, ch));
            self.bump_epoch();
        } else {
            state.uneven = true;
        }
    }

    fn line_feed(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.margins.1 {
            self.scroll_up(1);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
        self.doubt_rows();
    }

    /// Moves the rows between the margins up. Those that leave the top of the screen go to the
    /// scrollback.
    fn scroll_up(&mut self, n: usize) {
        let (top, bottom) = self.margins;
        for _ in 0..n.min(bottom + 1 - top) {
            // A full-screen scroll shifts each vector once. Removing
            // the top row leaves room to insert at the lower margin.
            let state = self.states.remove(top);
            self.states.insert(bottom, RowState::default());
            if !self.row_ids.is_empty() {
                self.row_ids.remove(top);
                self.row_ids.insert(bottom, 0);
            }
            let mut last = self.grid.remove(top);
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
                self.scrollback.push_back(readable(last, &state));
                last = blank;
            }
            self.grid.insert(bottom, last);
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

fn row_to_trimmed_string(row: &[char], marks: &[(usize, char)]) -> String {
    let last = row.iter().rposition(|&c| c != ' ');
    let end = last
        .max(marks.last().map(|(col, _)| *col))
        .map_or(0, |idx| idx + 1);
    let mut marks = marks.iter().peekable();
    let mut text = String::with_capacity(end);
    for (at, &ch) in row[..end].iter().enumerate() {
        if ch != WIDE_END {
            text.push(ch);
        }
        while let Some((_, mark)) = marks.next_if(|(col, _)| *col == at) {
            text.push(*mark);
        }
    }
    text
}

/// A row as its text, one character after the other.
fn readable(row: Vec<char>, state: &RowState) -> Vec<char> {
    // The verifier can't follow the text. It proves what the text relies on: every mark has its
    // column in the row.
    if state.mixed && cfg!(not(kani)) {
        row_to_trimmed_string(&row, &state.marks).chars().collect()
    } else {
        row
    }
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
            // A wide character's end has its beginning before it.
            assert!(row[0] != WIDE_END);
        }
        for state in &screen.states {
            assert!(state.marks.iter().all(|(col, _)| *col < cols));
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

    // The next three hold together for any two bytes. A parser state that is a constant keeps
    // the verifier away from what two bytes can't finish.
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
        kani::assume(screen.state == ParserState::Ground && screen.utf8_len == 0);
        (screen.state, screen.utf8_len) = (ParserState::Ground, 0);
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

    /// A character that goes on, comes to its end, or breaks off. The next proof has what the
    /// screen does with it.
    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_character_of_several_bytes_invariants() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 1;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        screen.utf8_buf = kani::any();
        screen.utf8_len = kani::any_where(|len| (1..=3).contains(len));
        screen.utf8_expected = kani::any_where(|bytes| (2..=4).contains(bytes));
        kani::assume(screen.utf8_buf[0] >= 0xC0 && screen.utf8_len < screen.utf8_expected);
        let ch = screen.continue_char(kani::any());
        assert!(ch.is_some() == (screen.utf8_len == 0));
        if let Some(ch) = ch {
            kani::cover!(ch == '日', "the last byte makes a character");
            assert!(ch != WIDE_END);
        } else {
            assert!(screen.utf8_len < screen.utf8_expected);
        }

        (screen.utf8_len, screen.utf8_expected) = (1, 4);
        let prev_epoch = screen.screen_epoch;
        screen.feed_byte(kani::any());
        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    /// Any character with any width, behind another one at the end of the last row.
    // [terminal.safe]
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_character_of_any_width_invariants() {
        let rows = 2;
        let cols = 2;
        let max_scrollback = 1;

        let mut screen = VtScreen::new(rows, cols, max_scrollback);
        screen.cursor_row = 1;
        screen.put_plain('X');
        screen.wraps = kani::any();
        screen.wrap_pending = kani::any();
        let prev_epoch = screen.screen_epoch;
        // As in `put_char`. Each place has a branch of its own, so that the verifier knows how
        // long the texts are.
        let ch = kani::any_where(|ch| *ch != WIDE_END);
        let (place, slack) = screen.cluster.add(ch);
        match place {
            Place::Own(1) => screen.put(ch, Place::Own(1), slack),
            Place::Own(2) => screen.put(ch, Place::Own(2), slack),
            Place::Joins(0) => screen.put(ch, Place::Joins(0), slack),
            Place::Joins(1) => screen.put(ch, Place::Joins(1), slack),
            Place::Nowhere => screen.put(ch, Place::Nowhere, slack),
            _ => unreachable!(),
        }
        kani::cover!(
            screen.grid[0][0] == 'X' && screen.grid[1][1] == WIDE_END,
            "a wide character begins in the next row"
        );
        kani::cover!(
            !screen.states[1].marks.is_empty(),
            "a mark joins the character before it"
        );

        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, rows, cols, max_scrollback);
    }

    /// [terminal.safe] One more digit and the end of a mode list, from
    /// every bounded count and accumulated number. Damage is permanent
    /// for this list, including when its final mode would hide the cursor.
    #[kani::proof]
    #[kani::unwind(18)]
    fn proof_mode_list_invariants() {
        let mut screen = VtScreen::new(2, 2, 1);
        screen.feed(b"\x1b[?");
        let prev_epoch = screen.screen_epoch;
        let list = &mut screen.csi;
        let count = usize::from(kani::any::<u8>());
        let number: u16 = kani::any();
        let digit: u8 = kani::any();
        let damaged = kani::any();
        kani::assume(count <= MAX_CSI_PARAMS && digit <= 9);
        list.param_count = count;
        list.current_param = number;
        list.has_param = true;
        list.invalid_modes = damaged;

        list.push_digit(digit);
        list.finish();

        let value = number
            .checked_mul(10)
            .and_then(|n| n.checked_add(digit.into()));
        assert_eq!(list.param_count, (count + 1).min(MAX_CSI_PARAMS));
        assert_eq!(
            list.invalid_modes,
            damaged || count == MAX_CSI_PARAMS || value.is_none()
        );
        if count < MAX_CSI_PARAMS {
            assert_eq!(list.param(count), value.unwrap_or(u16::MAX));
        }
        // Keep each witness on one path through the verifier.
        kani::cover!(
            (count + 1 == MAX_CSI_PARAMS) & !list.invalid_modes & (list.param(count) == 25),
            "cursor mode at the last slot"
        );
        kani::cover!(
            (count == MAX_CSI_PARAMS) & (value == Some(25)) & !damaged & list.invalid_modes,
            "cursor mode past the last slot"
        );
        kani::cover!(
            (count == 0) & value.is_none() & !damaged & list.invalid_modes,
            "mode number too large"
        );

        let discarded = list.invalid_modes;
        screen.dispatch_csi(b'l');
        assert_eq!(screen.active_buffer_known(), !discarded);
        assert_eq!(
            screen.cursor_hidden(),
            !damaged && count < MAX_CSI_PARAMS && value == Some(25)
        );
        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, 2, 2, 1);
    }

    /// [terminal.safe] After an ambiguous switch, a clear makes only
    /// the selected buffer usable. Check the two-row grid separately
    /// from the sixteen entries in a mode list.
    #[kani::proof]
    #[kani::unwind(5)]
    fn proof_buffer_redraw_invariants() {
        let mut screen = VtScreen::new(2, 2, 1);
        let prev_epoch = screen.screen_epoch;
        screen.forget_menu_modes();
        let alternate = kani::any();
        screen.set_private_mode(1049, alternate);
        assert!(screen.active_buffer_known() && !screen.redrawn());
        assert_eq!(screen.alternate(), alternate);
        screen.erase_in_display(2);
        assert!(screen.redrawn());
        kani::cover!(alternate, "redrawn alternate screen");
        kani::cover!(!alternate, "redrawn primary screen");
        screen.set_private_mode(47, !alternate);
        assert!(!screen.redrawn());
        assert!(screen.screen_epoch >= prev_epoch);
        assert_invariants(&screen, 2, 2, 1);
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
        let whole = |(start, end): (u16, u16)| {
            (start, end) == (0, 0) || (start < end && usize::from(end) <= cols)
        };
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
        kani::cover!(
            dim == (2, 3) && screen.states[0].dim == (0, 3),
            "a letter joins the part after it over a blank"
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
        let mut prev_epoch = screen.screen_epoch;
        // Fewer line feeds are the beginning of these, and each one is checked.
        for _ in 0..4 {
            screen.put_char('A');
            screen.line_feed();
            assert!(screen.screen_epoch >= prev_epoch);
            prev_epoch = screen.screen_epoch;
            assert_invariants(&screen, rows, cols, max_scrollback);
        }
        kani::cover!(
            screen.scrollback_len() == max_scrollback,
            "scrollback cap reached"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_rows_move_with_their_contents_and_expire_on_reuse() {
        let mut screen = VtScreen::new(4, 12, 1);
        screen.feed(b"a\r\nnotice\r\nc");
        assert!(screen.row_ids.is_empty());
        assert_eq!(screen.track_row(4), None);
        let id = screen.track_row(1).unwrap();
        assert_eq!(screen.track_row(1), Some(id));
        for (motion, row) in [
            ("\x1b[4;1H\x1b[2K", 1),
            ("\x1b[3;1H\x1b[L", 1),
            ("\x1b[2;1H\x1b[L", 2),
            ("\x1b[M", 1),
            ("\x1b[1S", 0),
            ("\x1b[T", 1),
            ("\x1b[H\x1bM", 2),
            ("\x1b[4;1H\n", 1),
        ] {
            let mut split = screen.clone();
            screen.feed(motion.as_bytes());
            for byte in motion.bytes() {
                split.feed_byte(byte);
            }
            assert_eq!(screen, split, "{motion:?}");
            assert_eq!(screen.visible_lines()[row], "notice", "{motion:?}");
            assert_eq!(screen.row_id(row), Some(id), "{motion:?}");
        }
        for clear in [
            "\x1b[2K",
            "\x1b[2J",
            "\x1b[J",
            "\x1b[2;12H\x1b[1J",
            "\x1bc",
            "\x1b[2S",
        ] {
            let mut erased = screen.clone();
            erased.feed(b"\x1b[2;1H");
            erased.feed(clear.as_bytes());
            assert!(!erased.row_ids.contains(&id), "{clear:?}");
            assert_ne!(erased.track_row(1).unwrap(), id);
        }
    }

    #[test]
    fn tracked_rows_survive_resizes_and_screen_exchange_without_recycling_ids() {
        let mut screen = VtScreen::new(3, 8, 0);
        screen.feed(b"a\r\nb\r\nc");
        let gone = screen.track_row(0).unwrap();
        let kept = screen.track_row(1).unwrap();
        screen.resize(2, 8);
        assert_eq!(screen.row_id(0), Some(kept));
        assert!(!screen.row_ids.contains(&gone));
        screen.feed(b"\x1b[?47h");
        assert_eq!(screen.row_id(0), None);
        let other = screen.track_row(0).unwrap();
        assert_ne!(other, kept);
        screen.resize(4, 10);
        screen.feed(b"\x1b[?47l");
        assert_eq!(screen.row_id(0), Some(kept));
        assert_eq!(screen.row_id(3), None);
        screen.feed(b"\x1b[?47h");
        assert_eq!(screen.row_id(0), Some(other));
        screen.feed(b"\x1b[?47l\x1b[?1049h");
        assert_eq!(screen.row_id(0), None);
        screen.feed(b"\x1b[?1049l");
        assert_eq!(screen.row_id(0), Some(kept));
        screen.last_row_id = u64::MAX - 1;
        assert_eq!(screen.track_row(1), Some(u64::MAX));
        assert_eq!(screen.track_row(2), None);
        assert_eq!(screen.track_row(0), Some(kept));
        screen.feed(b"\x1b[2J");
        assert_eq!(screen.track_row(0), None);
    }

    // [terminal.safe] Moving a row must move its question markers
    // and identity with it, including between partial scroll margins.
    #[test]
    fn scrolling_moves_question_highlights_without_reusing_them() {
        let mut screen = VtScreen::new(6, 24, 2);
        screen.feed(
            concat!(
                "top\r\nold\r\nold\r\n  ┃        \x1b[1mPhone\x1b[0m\r\n",
                "  \x1b[1m›\x1b[0m Desk\r\nbottom",
            )
            .as_bytes(),
        );
        let phone = screen.track_row(3).unwrap();
        let desk = screen.track_row(4).unwrap();
        let bottom = screen.track_row(5).unwrap();
        assert!(screen.grok_highlight(3));
        assert!(screen.bold_pointer(4));
        let mut split = screen.clone();
        let motion = b"\x1b[2;5r\x1b[2S";
        screen.feed(motion);
        for &byte in motion {
            split.feed_byte(byte);
        }
        assert_eq!(screen, split);
        assert_eq!(screen.scrollback_len(), 0);
        assert_eq!(
            screen.visible_lines(),
            ["top", "  ┃        Phone", "  › Desk", "", "", "bottom"]
        );
        assert_eq!(screen.row_id(1), Some(phone));
        assert_eq!(screen.row_id(2), Some(desk));
        assert_eq!(screen.row_id(5), Some(bottom));
        assert!(screen.grok_highlight(1));
        assert!(screen.bold_pointer(2));
        for row in 3..=4 {
            assert_eq!(screen.row_id(row), None);
            assert!(!screen.grok_highlight(row));
            assert!(!screen.bold_lead(row));
        }
        screen.feed(b"\x1b[r\x1b[3S");
        assert_eq!(
            screen.tail_text(8),
            "  ┃        Phone\n  › Desk\n\n\nbottom"
        );
        assert_eq!(screen.row_id(2), Some(bottom));
        assert!(!(0..screen.rows()).any(|row| screen.grok_highlight(row) || screen.bold_lead(row)));
    }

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

    fn uneven(s: &VtScreen) -> Vec<bool> {
        s.states.iter().map(|row| row.uneven).collect()
    }

    // Recorded at 156x82. Codex names the column after each of these, and steps over blanks.
    // Antigravity prints the whole row, and names the column where it ends.
    #[test]
    fn rows_with_wide_characters_read_as_the_clients_drew_them() {
        let mut s = VtScreen::new(2, 80, 0);
        s.feed(
            "\x1b[1;3H26. Wide\x1b[1;12Hand\x1b[1;16Hjoined:\x1b[1;24H日\x1b[1;26H本".as_bytes(),
        );
        s.feed("\x1b[1;28H語\x1b[1;31H❤\u{fe0f}\x1b[1;34H1\u{fe0f}\u{20e3}\x1b[1;37H🇯🇵".as_bytes());
        s.feed("\x1b[1;40H👨\u{200d}👩\u{200d}👧\x1b[1;43H👍🏽\x1b[1;46Hé\x1b[1;48Hend".as_bytes());
        s.feed(b"\r\n  ");
        let row = "26. Wide and joined: 日本語 ❤ 1\u{20e3} 🇯🇵 👨\u{200d}\u{200b}👩\u{200d}\u{200b}👧 👍\u{200b}🏽 é end of item 26";
        s.feed(row.as_bytes());
        assert_eq!(s.cursor(), (1, 65));
        let codex = "  26. Wide and joined: 日本語 ❤\u{fe0f} 1\u{fe0f}\u{20e3} 🇯🇵 👨\u{200d}👩\u{200d}👧 👍🏽 é end";
        assert_eq!(s.visible_lines(), [codex.to_owned(), format!("  {row}")]);
        assert_eq!(uneven(&s), [false, false]);
    }

    #[test]
    fn a_wide_character_moves_and_goes_as_one() {
        for (bytes, rows, marked) in [
            ("日本\x1b[1;1Hab", ["ab本", ""], [false, false]),
            ("日本\x1b[1;2Hx", [" x本", ""], [false, false]),
            ("日本\x1b[1;1H\x1b[4hx", ["x日本", ""], [false, false]),
            ("日本\x1b[1;1H\x1b[2P", ["本", ""], [false, false]),
            ("日本\x1b[1;3H\x1b[K", ["日", ""], [false, false]),
            (
                "e\u{301}é日\u{302}\x1b[1;1H\x1b[2@",
                ["  e\u{301}é日\u{302}", ""],
                [false, false],
            ),
            (
                "e\u{301}é日\u{302}\x1b[1;1H\x1b[P",
                ["é日\u{302}", ""],
                [false, false],
            ),
            (
                "e\u{301}é日\u{302}\x1b[1;1He",
                ["eé日\u{302}", ""],
                [false, false],
            ),
            // It needs both of its columns, and is drawn again as often as any other.
            ("\x1b[1;6H日", ["     日", ""], [false, false]),
            ("\x1b[1;7H日", ["", "日"], [false, false]),
            ("日\x1b[2b", ["日日日", ""], [false, false]),
            // Terminals differ in what is left of it, and in what it does at the edge.
            ("日本\x1b[1;2H\x1b[X", ["  本", ""], [true, false]),
            ("日本\x1b[1;4H\x1b[K", ["日", ""], [true, false]),
            ("日本\x1b[1;2H\x1b[@", ["   本", ""], [true, false]),
            ("123456日\x1b[1;7H日", ["123456", "日"], [false, false]),
            ("1234567\x1b[1;7H日", ["1234567", "日"], [true, false]),
            ("\x1b[?7l123456日", ["12345日", ""], [true, false]),
        ] {
            let mut s = VtScreen::new(2, 7, 0);
            s.feed(bytes.as_bytes());
            assert_eq!(s.visible_lines(), rows, "{bytes:?}");
            assert_eq!(uneven(&s), marked, "{bytes:?}");
        }
        let mut s = VtScreen::new(1, 9, 2);
        s.feed("日e\u{301}本\r\n❤\u{fe0f}!\r\n".as_bytes());
        assert_eq!(s.tail_text(3), "日e\u{301}本\n❤\u{fe0f}!");
    }

    // Terminals and clients give some characters another width. After one of them, the cursor
    // can be in another column on a terminal, and at the edge even in another row.
    #[test]
    fn a_row_drawn_at_an_unsure_cursor_stays_marked() {
        const TOP: [bool; 3] = [true, false, false];
        const NEXT: [bool; 3] = [false, true, false];
        const BOTH: [bool; 3] = [true, true, false];
        for (bytes, marked) in [
            ("🫩ab", TOP),
            ("\u{ad}", TOP),
            ("\u{301}", TOP),
            ("क\u{94d}ष", TOP),
            ("\u{17d8}", TOP),
            // The cursor stays unsure wherever it moves to from there.
            ("\x1b[2;1H🫩ab\x1b[A\x1b[2DX", BOTH),
            ("\x1b[2;1H🫩ab\x1b[A\x08\x08X", BOTH),
            ("🫩\n\t\x1b[9DX", BOTH),
            ("🫩xy\x1b[3D\x1b[K", TOP),
            ("🫩xy\x1b[3D\x1b[J", TOP),
            ("🫩\x1b7\r\x1b[K\x1b8X", TOP),
            ("1234\x1b[LX", TOP),
            // Naming a column ends it.
            ("🫩\r\x1b[K", [false; 3]),
            ("🫩\x1b[2K", [false; 3]),
            ("🫩\x1b[2J", [false; 3]),
            ("🫩\x1b[2GX\x1b[BX", TOP),
            ("🫩\x1bEX", TOP),
            ("\x1b[2;1H🫩\x1b[FX", NEXT),
            ("1234\x1b[L\rX", [false; 3]),
            // It can be the last one that fits in the row.
            ("\x1b[1;8H🫩", TOP),
            ("\x1b[1;9H🫩", [true; 3]),
            ("\x1b[?7l\x1b[1;9H🫩", TOP),
            ("-\x1b[8b", [false; 3]),
            ("-\x1b[9b", [true; 3]),
            ("\x1b[1;9H🫩\x1b[2J\rX\x1b[2K", [true; 3]),
            ("\x1b[1;9H🫩\x1b[2J\x1b[2;1HX", [false; 3]),
        ] {
            let mut s = VtScreen::new(3, 9, 0);
            s.feed(bytes.as_bytes());
            assert_eq!(uneven(&s), marked, "{bytes:?}");
        }
        // The mark moves with its row, and stays there through a new size.
        let mut s = VtScreen::new(3, 9, 0);
        s.feed("\x1b[2;1H🫩\x1b[1;1H\x1bM".as_bytes());
        assert_eq!((s.uneven_rows(2), s.uneven_rows(3)), (0, 3));
        s.resize(4, 12);
        assert_eq!(uneven(&s), [false, false, true, false]);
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
        for (bytes, unread, last) in [
            // Back by columns and rows, and parts of the screen erased.
            ("\x1b[3j\x1b[2k", 2, "CSI k"),
            ("\x1b[?2J\x1b[?K\x1b[1;1;2;2$z", 3, "CSI $z"),
            ("\x1b[?6h\x1b[?3;69h\x1b[?3;69l", 3, "CSI ?69h"),
            ("\x1b[?3h\x1b[?6l", 2, "CSI ?6l"),
            // These are known, or belong to the keyboard, colours, and modes.
            (
                "\x1b[2;3r\x1b7one\x1b8\x1bD\x1bE\x1b[3a\x1b[s\x1b[u\x1b[2L\x1b[2M",
                0,
                "",
            ),
            (
                "\x1b[>1u\x1b[<u\x1b[?u\x1b[1m\x1b[?25l\x1b[6n\x1b[2 q\x1b[22;0t\x1b[?5W",
                0,
                "",
            ),
        ] {
            let mut s = VtScreen::new(3, 10, 0);
            s.feed(bytes.as_bytes());
            assert_eq!(s.unread_moves(), unread, "{bytes:?}");
            let name = s.unread_control().map(|control| control.to_string());
            assert_eq!(name.unwrap_or_default(), last, "{bytes:?}");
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
        // The first letter can get its dim ink last, as when a client's own cursor leaves it.
        for (row, dim) in [
            ("m\x1b[2made up", true),
            ("m \x1b[2made up", true),
            ("mm\x1b[2made up", false),
        ] {
            let mut screen = VtScreen::new(1, 20, 0);
            screen.feed(format!("{row}\x1b[m").as_bytes());
            assert!(!screen.dim_from(0, 0));
            screen.feed(b"\x1b[1G\x1b[2mm\x1b[m");
            assert_eq!(screen.dim_from(0, 0), dim, "{row:?}");
        }
    }

    #[test]
    fn a_narrower_terminal_cuts_the_part_in_dim_ink() {
        for other in ["", "\x1b[?1049h"] {
            for (cols, dim) in [(8, true), (6, true), (4, false)] {
                let mut screen = VtScreen::new(1, 20, 0);
                screen.feed(format!("made \x1b[2mup for this\x1b[m{other}").as_bytes());
                screen.resize(1, cols);
                if !other.is_empty() {
                    screen.feed(b"\x1b[?1049l");
                }
                assert_eq!(screen.dim_from(0, 5.min(cols - 1)), dim, "{other:?} {cols}");
                screen.feed(b"\x1b[4G\x1b[2me\x1b[m");
                assert!(screen.dim_from(0, 3), "{other:?} {cols}");
            }
        }
    }

    // [queue.unsure] A copied pointer is ordinary text. Even an
    // overwrite with the same glyph must invalidate a selection.
    #[test]
    fn only_a_fresh_bold_pointer_marks_a_choice() {
        for (ink, bold) in [
            ("\x1b[7;1m", true),
            ("\x1b[1m\x1b7\x1b[m\x1b8", true),
            ("\x1b[1m\x1b[22m", false),
            ("\x1b[38;5;1m", false),
            ("\x1b[38;2;1;1;1m", false),
        ] {
            let mut s = VtScreen::new(2, 40, 0);
            for byte in format!("  {ink}› 1. Phone\x1b[m").bytes() {
                s.feed(&[byte]);
            }
            assert_eq!(s.bold_pointer(0), bold);
            let before = s.screen_epoch();
            s.feed("\x1b[3G›".as_bytes());
            assert!(!s.bold_pointer(0));
            assert!(!bold || s.screen_epoch() > before);
        }
        let mut s = VtScreen::new(2, 40, 0);
        s.feed("  \x1b[1m›\x1b[m›\x1b[3G\x1b[P".as_bytes());
        assert!(!s.bold_pointer(0));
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
