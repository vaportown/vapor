// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the parts of the screen and the loop that runs them agree on.
//!
//! A part never draws. It returns [`Line`]s, and each piece of text says what it means with a
//! [`Tone`]. `theme.rs` decides how a tone looks.

use vapor_proto::home::{Home, HomeReply, HomeRequest, Secs};

/// What a piece of text means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Ordinary text.
    Text,
    /// The title of a row.
    Title,
    /// Labels, ages, and anything that can wait.
    Dim,
    /// A word in the choice line that differs from the default.
    Changed,
    /// The highlighted answer, model, or effort. Its padding is part of the pill.
    On,
    /// Text that matched a search.
    Match,
    /// The mark or word of something running, waiting for you, or finished.
    Working,
    NeedsYou,
    Done,
    /// Little usage left, a signed-out login, or something that failed.
    Low,
}

/// Names something to click or tap. Only the part that made it reads it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tap(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text {
        text: String,
        tone: Tone,
        tap: Option<Tap>,
    },
    /// A bar that shows this percentage left, this many cells wide.
    Bar { left: u8, cells: u16 },
}

impl Piece {
    pub fn new(tone: Tone, text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            tone,
            tap: None,
        }
    }

    pub fn tap(tone: Tone, text: impl Into<String>, tap: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            tone,
            tap: Some(Tap(tap.into())),
        }
    }

    /// Cells it takes on screen.
    pub fn width(&self) -> usize {
        match self {
            Self::Text { text, .. } => unicode_width::UnicodeWidthStr::width(text.as_str()),
            Self::Bar { cells, .. } => usize::from(*cells),
        }
    }
}

/// One row. The loop cuts `left` with an ellipsis before it touches `right`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub left: Vec<Piece>,
    pub right: Vec<Piece>,
    /// Cells of space before `left`.
    pub indent: u16,
    /// This row has the highlight. The loop draws the orange mark before it.
    pub marked: bool,
    /// Where the text cursor stands, in cells from the start of `left`.
    pub cursor: Option<u16>,
    /// Clicking anywhere on the row does this, unless a piece has its own tap.
    pub tap: Option<Tap>,
    /// Names the row from one frame to the next, such as a session ID. The loop uses it to
    /// notice a row that moved, so that a tap never lands on the wrong one.
    pub key: String,
}

impl Line {
    pub fn new(key: impl Into<String>, left: Vec<Piece>) -> Self {
        Self {
            key: key.into(),
            left,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn right(mut self, right: Vec<Piece>) -> Self {
        self.right = right;
        self
    }

    #[must_use]
    pub fn blank() -> Self {
        Self::default()
    }

    /// The words on the row, for tests and for a host that draws plain text.
    pub fn text(&self) -> String {
        let words = |pieces: &[Piece]| -> String {
            pieces
                .iter()
                .map(|p| match p {
                    Piece::Text { text, .. } => text.clone(),
                    Piece::Bar { left, .. } => format!("[{left}%]"),
                })
                .collect()
        };
        let (left, right) = (words(&self.left), words(&self.right));
        if right.is_empty() {
            left
        } else {
            format!("{left}  {right}")
        }
    }
}

/// What a part may need to know to lay out its lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cx {
    /// Cells between the margins.
    pub width: u16,
    /// Rows this part may use. It scrolls when it needs more.
    pub rows: u16,
    /// This part has the highlight or the text cursor.
    pub focused: bool,
    pub now: Secs,
    /// Seconds to add to `now` for the time on the wall.
    pub utc_offset: i32,
}

impl Cx {
    /// A phone, or a narrow split.
    pub const fn narrow(&self) -> bool {
        self.width < 60
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Code {
    Char(char),
    Enter,
    Tab,
    Esc,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

/// A key press. `Tab` with `shift` is Shift+Tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: Code,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Key {
    pub const fn plain(code: Code) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// The letter this key types, if it types one.
    pub const fn letter(&self) -> Option<char> {
        match self.code {
            Code::Char(c) if !self.ctrl && !self.alt => Some(c),
            _ => None,
        }
    }
}

/// The parts, from top to bottom. First run takes the place of usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Which {
    Prompt,
    Queue,
    Sessions,
    Missions,
    Usage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Then {
    /// Send this. The reply comes back to the same part.
    Ask(HomeRequest),
    /// Move the highlight.
    Focus(Which),
    /// Show these words in the choice line until the next key.
    Say(String),
    /// Open the prompt in the person's editor.
    Edit,
    Quit,
}

/// What a key or a tap did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Did {
    /// This part has no use for the key. The loop tries the next owner: letters and pasted
    /// text go to the prompt, and Up, Down, and Esc move the highlight.
    Pass,
    Done,
    And(Then),
}

/// Which way the highlight came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    Above,
    Below,
}

/// One part of the screen.
pub trait Part {
    /// The rows to draw, or none when there is nothing to say. Runs for each frame, so it
    /// must be quick and must not change anything.
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line>;

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did;

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did;

    fn paste(&mut self, _text: &str, _home: &Home, _cx: &Cx) -> Did {
        Did::Pass
    }

    /// The highlight arrived.
    fn enter(&mut self, _from: From, _home: &Home, _cx: &Cx) {}

    /// The highlight left.
    fn leave(&mut self) {}

    /// The part is open and wants the whole screen under the prompt.
    fn open(&self) -> bool {
        false
    }

    /// The daemon's state changed. Keep the highlight on the same item if it is still there.
    fn changed(&mut self, _home: &Home, _cx: &Cx) {}

    /// The answer to the last [`Then::Ask`] from this part.
    fn reply(&mut self, _reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        Did::Done
    }

    /// What to keep when Vapor restarts, such as an unsent prompt.
    fn save(&self) -> serde_json::Value {
        serde_json::Value::Null
    }

    fn restore(&mut self, _saved: serde_json::Value) {}
}
