// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the parts of the screen and the loop that runs them agree on.
//!
//! A part never draws. It returns [`Line`]s, and each piece of text says what it means with a
//! [`Tone`]. `theme.rs` decides how a tone looks.
//!
//! What the loop does with the lines, so that no part has to:
//!
//! - It draws the heading of each part from its [`Head`], and one last row for the whole
//!   screen from the [`Foot`] of the part with the highlight.
//! - It puts one blank row between parts where headings take three rows, and none where they
//!   take one.
//! - It draws the margins, the highlight's mark, the pills, and everything that moves.
//! - It scrolls. A part returns every row it has, and the loop keeps the marked one in view.
//! - It sends a tap to the part that owns the row, after giving that part the highlight.
//! - It ignores a second Enter, and a tap on a row that has only just appeared or moved.
//! - It selects, copies, and cuts in the text field that a part gives out in [`Part::field`].
//! - It cuts what doesn't fit and drops control characters, so any text is safe in a piece.

use crate::cursor::{Cut, Field};
use crate::curve::Slice;
use crate::fit::{self, Token};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use vapor_proto::home::{Client, Home, HomeReply, HomeRequest, OurGroup, Secs, Session};

/// What a piece of text means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Primary information such as login names, percentages, and nonzero session counts.
    Text,
    /// The title of a row.
    Title,
    /// The folder name, tinted alike wherever its session appears.
    Project(u8),
    /// The name in a heading. The painter makes its capitals.
    Name,
    /// Column labels, ages, and zero counts.
    Dim,
    /// Share of a quota left, from empty to full.
    Remaining(u8),
    /// What works, has passed, or is ready: `✓`, `ready`, `100%`. Green.
    Good,
    /// What runs low, waits, or counts down: under a quarter left, a login on hold. Amber.
    Caution,
    /// A choice that differs from the default. Amber as well.
    Changed,
    /// The seconds of a time that is almost up. Amber, too. They change all the time, so they
    /// are no reason to read the row again.
    Soon,
    /// The highlighted answer, model, or effort: contrasting words on purple. Give every answer one
    /// space on each side, highlighted or not: the padding is part of the pill, and the words
    /// never move.
    On,
    /// Text that matched a search.
    Match,
    /// Formatting in a reply, independent of the status of the session.
    Markdown(Inline),
    /// Something runs. Green, and a piece that is only `●` in this tone moves.
    Working,
    /// A session at work, with its client's pattern and recent output.
    Spin(crate::motion::Spinner),
    /// Words about work that goes on after a turn, such as a landing. Green, and a gray light
    /// passes behind them from time to time. No light ever changes the words.
    Flow,
    /// The count that lights once when a request arrives.
    Pulse,
    /// The microphone is open. This `●` is purple, and it stands still, because the level of the
    /// voice moves beside it.
    Live,
    /// The sign of a request with a high risk, or of something that failed. This is red. Any
    /// other request has an amber sign or one in the color of text, and what goes on by itself,
    /// such as at the next reset, has a dim one.
    NeedsYou,
    Done,
    /// The same red for words, such as those of a refused prompt or a signed-out login.
    Low,
    /// Supporting information such as reset times, rates, and conversation excerpts.
    Quiet,
    /// A line that an edit added.
    Added,
    /// A line that an edit removed, or the word on a step that failed. It asks for
    /// nothing, so its red is softer than that of `NeedsYou`.
    Removed,
}

/// Marks can nest, including a code span inside a link in a heading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Inline {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
    pub pull: bool,
}

/// What lies behind a whole row, also behind one without words.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Ground {
    /// The terminal's own background.
    #[default]
    None,
    /// A soft shade. The words of a conversation stand on it, so that nobody takes them for
    /// words of Vapor.
    Soft,
    /// The same with a little red, for what waits for an answer.
    Alarm,
}

/// The sign before a text field, and before nothing else.
pub const FIELD: char = '❯';

/// How the screen draws a row that it makes itself. A part returns a [`Head`] and a [`Foot`]
/// and never needs to know it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Form {
    /// A row of a part.
    #[default]
    Row,
    /// A line from one end of the column to the other, with the words on it.
    Rule,
    /// The words of a heading between two lines. The sign stands where a row has its mark.
    Title,
    /// The words at the foot of the screen.
    Foot,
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
    Bar {
        left: u8,
        cells: u16,
        /// The color of what is left.
        tone: Tone,
    },
    /// One row of a curve, which `curve.rs` makes.
    Curve(Slice),
    /// One visible row of a decision image. A tap opens that side on its own.
    Preview {
        preview: crate::pictures::Preview,
        cells: u16,
        tap: Tap,
    },
    /// The mark of a product. Without pictures, Vapor's own is a sign, and the cells of a
    /// client's stay empty.
    Mark(Mark),
    /// A four-cell switch. A diagram has no tap.
    Switch {
        on: bool,
        tone: Tone,
        tap: Option<Tap>,
    },
    /// A keyboard shortcut cap (such as `⌘,` or `⌘J`).
    Keycap(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mark {
    Vapor,
    Client(Client),
}

impl Mark {
    /// Vapor's own where the terminal shows no pictures.
    pub const SIGN: &str = OurGroup::Screen.heading().0;

    /// Cells that it takes in a row. Vapor's own stands in a heading, where every sign has one.
    pub const fn cells(self) -> u16 {
        match self {
            Self::Vapor => 1,
            Self::Client(_) => 2,
        }
    }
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

    pub fn keycap(label: impl Into<String>) -> Self {
        Self::Keycap(label.into())
    }

    pub const fn switch(on: bool, tone: Tone) -> Self {
        Self::Switch {
            on,
            tone,
            tap: None,
        }
    }

    /// Cells it takes on screen.
    pub fn width(&self) -> usize {
        match self {
            Self::Text { text, .. } => text.width(),
            Self::Bar { cells, .. } | Self::Preview { cells, .. } => usize::from(*cells),
            Self::Curve(slice) => usize::from(slice.cells),
            Self::Mark(mark) => usize::from(mark.cells()),
            Self::Switch { .. } => 4,
            Self::Keycap(label) => label.width() + 2,
        }
    }
}

/// What a row does while the rows of an open part scroll.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stick {
    #[default]
    No,
    /// Stays at the top until the next heading takes its place, such as a group's name.
    Heading,
    /// Always stays at the top, such as the count and the search field.
    Top,
}

/// The key of the choice line. [`Then::Say`] puts its words there.
pub const CHOICE: &str = "choice";

/// The key of the heading above a list that belongs to the prompt, such as the models. The
/// rows after it scroll by themselves.
pub const LIST: &str = "list";

/// The key of the row with a [`Head`]. That row has the highlight while the part has it and
/// none of its own rows is marked.
pub const HEAD: &str = "head";

/// How a row goes on from the one above it. A column breaks the lines of a text, and a copy has
/// the lines without the breaks. Blanks at the start of a row that goes on only show that it does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Join {
    /// A line begins here.
    #[default]
    Line,
    /// The line goes on after a space that no row shows.
    Space,
    /// The line goes on in the middle of a word.
    Word,
}

impl Join {
    /// For the nth row of one line that breaks only at spaces.
    pub(crate) const fn nth(n: usize) -> Self {
        if n == 0 { Self::Line } else { Self::Space }
    }
}

/// One row. The loop cuts `left` with an ellipsis before it touches `right`.
///
/// A row that begins with a pill starts one cell early, and one that ends with a pill ends one
/// cell late, so that the words line up with the rows around it. A pill is something to press,
/// or [`Tone::On`], with a space at both ends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub left: Vec<Piece>,
    pub right: Vec<Piece>,
    /// Cells of space before `left`.
    pub indent: u16,
    /// This row has the highlight. The loop draws `▸` before it, and a shade behind every row
    /// with the same key.
    pub marked: bool,
    /// Where the text cursor stands, in cells from the start of `left`.
    pub cursor: Option<u16>,
    /// The selected cells, from the start of `left`. The row with the cursor has a range while
    /// anything is selected, also an empty one, and then the cursor doesn't show.
    pub selected: Option<Range<u16>>,
    /// Clicking anywhere on the row does this, unless a piece has its own tap.
    pub tap: Option<Tap>,
    /// Names the item that the row belongs to from one frame to the next, such as a session
    /// ID. Rows of one item share it. The loop uses it to notice an item that moved, so that
    /// a tap never lands on the wrong one, and to scroll a whole item into view.
    pub key: String,
    /// An answer is about the words on this row. Enter and taps on its item wait until the
    /// words have been on screen for a moment.
    pub asks: bool,
    /// A line of a request that scrolls inside one item. Its place in the
    /// request can change while the item's title and actions stay put.
    pub review: Option<String>,
    /// The words that an answer is about go on in the preview, such as after "23 more lines".
    /// Enter and the answers of this item count once the preview has shown all of them for a
    /// moment. Before that, a tap on an answer counts as a tap on its row.
    pub more: bool,
    pub stick: Stick,
    /// Drawn in the margin where the mark goes, such as the bracket that joins sessions in
    /// one tab. The mark covers it.
    pub edge: Option<char>,
    /// In the preview it begins two cells before words with an indent of 2, and in a tile one
    /// cell before them. It ends at the right margin.
    pub ground: Ground,
    pub form: Form,
    /// The heading belongs to the part with the highlight.
    pub lit: bool,
    /// Text of more than one row says here where its lines begin.
    pub join: Join,
    /// Its number among the rows that scroll together, from the first one of them on. The screen
    /// gives it out, and a row that stands still has none.
    pub nth: Option<usize>,
    /// So many pieces at the start of `left` are a label in a column of its own. The text of the
    /// row begins after them.
    pub label: usize,
    /// The rows out of view that the line on this row goes on in, for whoever selects all of it.
    /// The screen adds them.
    pub beyond: Vec<Line>,
}

impl Line {
    pub fn new(key: impl Into<String>, left: Vec<Piece>) -> Self {
        Self {
            key: key.into(),
            left,
            ..Self::default()
        }
    }

    /// A heading inside a part, such as `Models` under the prompt. It takes one row in every
    /// pane and has no sign. The heading of the part itself is a [`Head`].
    pub fn heading(key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            form: Form::Rule,
            ..Self::new(key, vec![Piece::new(Tone::Name, name)])
        }
    }

    #[must_use]
    pub fn right(mut self, right: Vec<Piece>) -> Self {
        self.right = right;
        self
    }

    #[must_use]
    pub const fn joined(mut self, join: Join) -> Self {
        self.join = join;
        self
    }

    /// The first `pieces` of the row are a label in a column of its own.
    #[must_use]
    pub const fn labelled(mut self, pieces: usize) -> Self {
        self.label = pieces;
        self
    }

    /// The rows of a text in one tone. Whoever selects a command or a path in them copies it in
    /// one piece.
    pub fn flow(key: &str, tone: Tone, text: &str, width: usize) -> Vec<Self> {
        let line = |(row, join)| Self::new(key, vec![Piece::new(tone, row)]).joined(join);
        flow(text, width, 0).into_iter().map(line).collect()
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
                    Piece::Curve(slice) => slice.text(),
                    Piece::Preview { .. } => String::new(),
                    Piece::Mark(Mark::Vapor) => Mark::SIGN.into(),
                    Piece::Mark(Mark::Client(client)) => format!("({})", client.name()),
                    Piece::Switch { on: true, .. } => "[─●]".into(),
                    Piece::Switch { on: false, .. } => "[○─]".into(),
                    Piece::Keycap(label) => format!("[{label}]"),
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

/// The heading of a part, or of the preview. The part says what stands there, and the screen
/// draws it, so that all of them look the same: in one row with a line through it, or in three
/// rows where the pane has them. The part never needs to know which.
///
/// The screen picks the longest forms of the words that fit. They get the same cells in one
/// row and in three, so no word changes with the height of the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub sign: Piece,
    /// In sentence case. The painter makes the capitals. It is empty where the words speak for
    /// themselves, such as the model and the effort above the prompt.
    pub name: &'static str,
    /// What follows the name, such as `5 working` and `1 done`.
    pub left: Vec<Token>,
    /// A summary, or what the keys do.
    pub right: Vec<Token>,
    /// Clicking the heading does this, unless a word has a tap of its own.
    pub tap: Option<Tap>,
}

impl Head {
    /// The heading of a part, with its sign and its name.
    #[must_use]
    pub fn of(which: Which) -> Self {
        let (sign, name) = which.heading();
        Self {
            name,
            ..Self::about(sign, Vec::new())
        }
    }

    /// A heading without a name, such as the title of a session above its preview.
    #[must_use]
    pub const fn about(sign: Piece, left: Vec<Token>) -> Self {
        Self {
            sign,
            name: "",
            left,
            right: Vec::new(),
            tap: None,
        }
    }

    /// The cells for all of its words in a column of this width. Its two ends and the sign
    /// have theirs already.
    #[must_use]
    pub const fn room(width: u16) -> u16 {
        width.saturating_sub(5)
    }

    #[must_use]
    pub fn left(mut self, left: Vec<Token>) -> Self {
        self.left = left;
        self
    }

    #[must_use]
    pub fn right(mut self, right: Vec<Token>) -> Self {
        self.right = right;
        self
    }

    #[must_use]
    pub fn tap(mut self, tap: impl Into<String>) -> Self {
        self.tap = Some(Tap(tap.into()));
        self
    }

    /// Its rows in a column of this width: a line, the words, and another line, or all of it
    /// in one row. `lit` says that its part has the highlight.
    pub(crate) fn rows(self, width: u16, tall: bool, lit: bool) -> Vec<Line> {
        let name = (!self.name.is_empty()).then(|| Token::new(Tone::Name, self.name));
        let left = name.into_iter().chain(self.left).collect();
        let mut words = fit::line(left, self.right, Self::room(width));
        let space = Piece::new(Tone::Dim, if tall { "  " } else { " " });
        words.left.splice(0..0, [self.sign, space]);
        let row = |form, lit, words| Line {
            form,
            lit,
            key: HEAD.into(),
            tap: self.tap.clone(),
            stick: Stick::Top,
            ..words
        };
        if tall {
            vec![
                row(Form::Rule, lit, Line::blank()),
                row(Form::Title, lit, words),
                row(Form::Rule, false, Line::blank()),
            ]
        } else {
            vec![row(Form::Rule, lit, words)]
        }
    }
}

/// The last row of the screen, which all parts share. The one with the highlight says what
/// stands there. Where it says nothing, the screen writes the title of the highlighted row, and
/// `↵ open`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Foot {
    /// What the highlighted row had to shorten, written out: the whole address of a login, the
    /// whole name of a model, a folder, or what exactly an answer does.
    pub left: Vec<Token>,
    /// What Enter does there.
    pub right: Vec<Token>,
}

/// What a part may need to know to lay out its lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cx {
    /// Cells between the margins.
    pub width: u16,
    /// Rows on screen for this part, which is also how far Page Down goes. The prompt keeps
    /// its text within them. Any other part may return more rows, and the loop scrolls.
    pub rows: u16,
    /// Rows that this part may take under its heading while it is closed. It returns its
    /// fullest form that fits. Without a number, the screen asks how short it can be, and a
    /// list with a heading needs no row at all.
    pub room: Option<u16>,
    /// Headings take three rows, because the pane is so high that all lists still have theirs.
    /// A part can then give a row of its own to what stands in the [`Foot`] otherwise, such as
    /// the folder and the keys under the prompt. A request that comes or goes never changes it.
    pub tall: bool,
    /// The [`Foot`] has a row. The lowest panes have none, so a part says everything in its own
    /// rows there.
    pub foot: bool,
    /// The terminal shows pictures, so a client's mark can take the place of its letters.
    pub pictures: bool,
    /// Sessions have a grid apart from the lists, even while a detail covers it. See [`Part::tiles`].
    pub tiles: bool,
    /// The width and the rows of the preview, or nothing while there is none.
    pub beside: Option<(u16, u16)>,
    /// This part has the highlight or the text cursor.
    pub focused: bool,
    pub now: Secs,
    /// Seconds to add to `now` for the time on the wall.
    pub utc_offset: i32,
}

impl Cx {
    /// A phone, or a narrow split: the pane has 50 columns or fewer. Rows need space for a
    /// thumb. A tap on the blank row under a line counts as a tap on the line.
    pub const fn narrow(&self) -> bool {
        self.width < 48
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
    /// Speaks where somebody can type.
    F2,
    F4,
    F6,
    F12,
    /// Cmd+C and Ctrl+Shift+C. The loop copies what is selected, so no part gets this one.
    Copy,
    /// Cmd+X and Ctrl+Shift+X.
    Cut,
    /// Cmd+A: select everything.
    All,
    /// Cmd+Z, and with Shift Cmd+Shift+Z. This one and the next mean what Ctrl+Z and Ctrl+U do in
    /// a text input, and nothing outside of one.
    Undo,
    /// Cmd+Backspace: delete up to the start of the line.
    Erase,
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

/// The parts, from top to bottom. Setup shows what is left to do, and it stands in for usage
/// while no login is set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Which {
    Prompt,
    Queue,
    Sessions,
    Missions,
    Setup,
    Usage,
}

impl Which {
    /// The sign and the name in the heading.
    fn heading(self) -> (Piece, &'static str) {
        let (sign, name) = match self {
            Self::Prompt | Self::Setup => return (Piece::Mark(Mark::Vapor), ""),
            Self::Queue => ("!", "Needs you"),
            Self::Sessions => OurGroup::Sessions.heading(),
            Self::Missions => OurGroup::Missions.heading(),
            Self::Usage => ("◔", "Usage"),
        };
        (Piece::new(Tone::Title, sign), name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Then {
    /// Pin this session and give its reply field the keyboard.
    Detail(String),
    /// Read the conversation and return to this version of the request.
    ReadMessage {
        session: String,
        request: (String, String),
    },
    /// Send this. The reply comes back to the same part.
    Ask(HomeRequest),
    /// Move the highlight.
    Focus(Which),
    /// Go to that part, as if this place in it had been tapped.
    Tap(Which, Tap),
    /// Show these words in the choice line until the next key.
    Say(String),
    /// Keep directions for the sign-in page with the request that opened it.
    SignIn {
        request: (String, String),
        opened: bool,
    },
    /// Open this text in the person's editor. The result comes back in [`Part::edited`].
    Edit(String),
    /// Show the page with every key.
    Keys,
    Quit,
}

/// What a key or a tap did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Did {
    /// This part has no use for the key. The loop tries the next owner. Up and Down move the
    /// highlight to the part above or below, and in a wide pane, Right moves it to the tiles.
    /// Everything else goes to the prompt: letters, pasted text, Tab, and Shift+Tab. Esc moves
    /// the highlight there.
    ///
    /// Two keys always go to the same part first: Ctrl+F to the sessions, which open their
    /// search, and Ctrl+C to the prompt. When an empty prompt passes on Ctrl+C, the loop asks
    /// for a second press and quits.
    Pass,
    Done,
    And(Then),
    /// A letter acted on the highlight, as `L` does on an item of the queue. When other letters
    /// follow within a moment, it was the start of a sentence: the loop calls
    /// [`Part::take_back`] and types all of them in the prompt. What it asks the daemon waits
    /// until then. The same letter again acts again.
    Letter(Option<Then>),
}

/// What a part shows in columns of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tiles {
    /// The search, while it is open. It stands under the heading, which runs across all tiles.
    /// Neither of them scrolls, and there is room for one row.
    pub field: Vec<Line>,
    pub groups: Vec<Group>,
    /// The key of the item with the highlight. The loop marks its tile while this part has the
    /// highlight.
    pub at: Option<String>,
    /// Each tile has three rows, also when there is room for more of them. What a search finds
    /// then stays in its place while someone types.
    pub low: bool,
}

/// Items that stand together under a name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    /// Stands above the first item.
    pub name: Option<Line>,
    /// The key of each item, in order. [`Part::tile`] returns its rows.
    pub items: Vec<String>,
    /// The items take one row each and stand under each other, such as closed sessions.
    pub list: bool,
    /// The others matter more. While there is no room for all of this group, only its name is
    /// there, as an item of its own.
    pub last: bool,
}

/// Which way the highlight came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    Above,
    Below,
    /// A tap on a bottom tab returns to the highlighted item.
    Tab,
}

/// A wheel or a page button scrolls the item under the pointer.
#[derive(Debug, Clone, Copy)]
pub enum ScrollBy {
    Lines(i16),
    Top,
    Prev,
    Next,
    End,
}

/// The same ordered requests and highlight that the terminal presents.
#[cfg(feature = "desktop")]
#[derive(Default)]
pub struct DesktopInbox<'a> {
    pub items: Vec<&'a vapor_proto::home::Need>,
    pub selected: usize,
    pub question: Option<crate::queue::QuestionStatus>,
    pub can_select: bool,
}

/// [sessions.count] [missions.list] Keep the first order of a list for the
/// lifetime of the screen. A request can temporarily take a card to the
/// front without changing where it belongs when the request ends.
#[derive(Debug, Default)]
pub(crate) struct ListOrder(std::collections::HashMap<String, usize>);

impl ListOrder {
    /// Sort arrivals together after the surviving cards. Forget departed IDs.
    pub(crate) fn update<'a, T: 'a, K: Ord>(
        &mut self,
        mut rows: Vec<&'a T>,
        id: impl Fn(&T) -> &str,
        initial: impl Fn(&'a T) -> K,
    ) {
        let known = rows.iter().all(|row| self.0.contains_key(id(row)));
        if known && rows.len() == self.0.len() {
            return;
        }
        // The stable second sort keeps priority order only among arrivals.
        if !known {
            rows.sort_by_cached_key(|row| initial(row));
        }
        if !self.is_empty() {
            rows.sort_by_cached_key(|row| self.key(id(row), false));
        }
        self.0 = rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| (id(row).to_owned(), i))
            .collect();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn key(&self, id: &str, needs_you: bool) -> (bool, usize) {
        (!needs_you, self.0.get(id).copied().unwrap_or(usize::MAX))
    }
}

/// One part of the screen.
pub trait Part {
    /// Names before fitting them to terminal cells, in this part's display order.
    #[cfg(feature = "desktop")]
    fn desktop_sessions<'a>(&'a self, _home: &'a Home) -> Option<crate::sessions::DesktopList<'a>> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_missions<'a>(&self, _home: &'a Home) -> Vec<&'a vapor_proto::home::Mission> {
        Vec::new()
    }

    #[cfg(feature = "desktop")]
    fn desktop_search(&mut self, _words: &str, _home: &Home, _cx: &Cx) -> bool {
        false
    }

    /// Only the new-session field can lend its draft to the overview.
    #[cfg(feature = "desktop")]
    fn desktop_return(&mut self, _key: &str, _home: &Home, _cx: &Cx) {}

    #[cfg(feature = "desktop")]
    fn desktop_prompt(&self) -> Option<&Field> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_choice(&self, _home: &Home) -> (String, String) {
        Default::default()
    }

    #[cfg(feature = "desktop")]
    fn desktop_edit(&mut self, _edit: &mut dyn FnMut(&mut Field) -> bool, _home: &Home) -> bool {
        false
    }

    #[cfg(feature = "desktop")]
    fn desktop_destinations(
        &self,
        _home: &Home,
        _cx: &Cx,
    ) -> Vec<crate::prompt::destinations::Destination> {
        Vec::new()
    }

    #[cfg(feature = "desktop")]
    fn desktop_pick(
        &mut self,
        _item: &crate::prompt::destinations::Destination,
        _home: &Home,
        _cx: &Cx,
    ) -> bool {
        false
    }

    /// The same prompt and queue that respond to keys supply these offers.
    /// A native host cannot invent destinations, answers, or operation keys.
    #[cfg(feature = "desktop")]
    fn desktop_start(&self, _home: &Home, _cx: &Cx) -> Option<vapor_proto::home::Choice> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_defaults(&self, _home: &Home) -> Option<crate::settings::Defaults> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_configure(
        &mut self,
        _home: &Home,
        _defaults: &crate::settings::Defaults,
        _change: Option<usize>,
    ) -> Option<Did> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_recovery_menu<'a>(
        &self,
        _home: &'a Home,
        _now: Secs,
    ) -> Option<crate::usage::RecoveryMenu<'a>> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_recover(
        &mut self,
        _home: &Home,
        _now: Secs,
        _offer: &crate::usage::Recovery,
    ) -> Option<Did> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_preference(
        &self,
        _home: &Home,
        _key: vapor_proto::settings::Setting,
    ) -> Option<crate::settings::Preference> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_save(&mut self, _home: &Home, _offer: &crate::settings::Preference) -> Option<Did> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_launch(
        &mut self,
        _home: &Home,
        _cx: &Cx,
        _choice: &vapor_proto::home::Choice,
    ) -> Option<Did> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_inbox<'a>(&'a self, _home: &'a Home, _cx: &Cx) -> DesktopInbox<'a> {
        DesktopInbox::default()
    }

    #[cfg(feature = "desktop")]
    fn desktop_request(&mut self, _home: &Home, _cx: &Cx, _index: usize) -> bool {
        false
    }

    #[cfg(feature = "desktop")]
    fn desktop_question<'a>(
        &self,
        _home: &'a Home,
        _cx: &Cx,
    ) -> Option<&'a vapor_proto::home::Need> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_selected(&self, _need: &vapor_proto::home::Need) -> Option<u16> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_ticks(&mut self, _need: &vapor_proto::home::Need, _picks: u16) {}

    #[cfg(feature = "desktop")]
    fn resume_answer(
        &mut self,
        _home: &Home,
        _cx: &Cx,
        _need: &vapor_proto::home::Need,
        _answer: vapor_core::presentation::AnswerState,
    ) {
    }

    #[cfg(feature = "desktop")]
    fn desktop_words(&self, _need: &vapor_proto::home::Need) -> Option<&Field> {
        None
    }

    #[cfg(feature = "desktop")]
    fn desktop_write(
        &mut self,
        _home: &Home,
        _cx: &Cx,
        _need: &vapor_proto::home::Need,
        _edit: &mut dyn FnMut(&mut Field) -> bool,
    ) -> bool {
        false
    }

    #[cfg(feature = "desktop")]
    fn desktop_answer(
        &mut self,
        _home: &Home,
        _cx: &Cx,
        _need: &vapor_proto::home::Need,
        _choice: vapor_core::presentation::AnswerState,
        _shown: &vapor_proto::home::Given,
    ) -> Option<Did> {
        None
    }

    /// [queue.first] Open the selected client's question without choosing an answer.
    fn reveal_question(
        &mut self,
        _version: &(String, String),
        _home: &Home,
        _cx: &Cx,
    ) -> Option<HomeRequest> {
        None
    }

    /// The rows to draw, or none when there is nothing to say. Runs for each frame, so it
    /// must be quick and must not change anything.
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line>;

    /// Extra rows for the selected request after measuring the lists in their usual places.
    fn set_spare_rows(&mut self, _rows: usize) {}

    /// Scroll the text under the pointer without moving the surrounding list.
    fn scroll_request(&mut self, _key: &str, _by: ScrollBy, _home: &Home, _cx: &Cx) -> bool {
        false
    }

    /// The heading above these rows, or none when there is nothing to say. A part can have a
    /// heading and no rows, such as sessions in a very low pane. The heading has the highlight
    /// then, and Enter goes to the part as always. Only the queue's "All clear" leads nowhere.
    fn head(&self, _home: &Home, _cx: &Cx) -> Option<Head> {
        None
    }

    /// What the last row of the screen says while this part has the highlight.
    fn foot(&self, _home: &Home, _cx: &Cx) -> Foot {
        Foot::default()
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did;

    /// The text cursor stands in an empty field. There, `?` shows the keys. In a text it is a
    /// letter as any other.
    fn awaits_text(&self) -> bool {
        false
    }

    /// Undo a [`Did::Letter`], because it was the start of a sentence. `asked` is what it
    /// wanted from the daemon, which never heard of it. After several presses this comes once
    /// for each, the last one first. The prompt then gets the letters again, as text.
    fn take_back(&mut self, _asked: Option<&HomeRequest>, _home: &Home, _cx: &Cx) {}

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did;

    /// The same tap with its place, in cells from the start of the row's `left`. A text field
    /// uses it to put the cursor there.
    fn tap_at(&mut self, tap: &Tap, _cell: u16, home: &Home, cx: &Cx) -> Did {
        self.tap(tap, home, cx)
    }

    /// Whether this part currently shows a text field that empty space below it should focus.
    fn has_input(&self, _home: &Home, _cx: &Cx) -> bool {
        false
    }

    /// Clicking empty space that belongs to this part focuses its active text field, if any. A
    /// drag goes on from there, see [`Field::tap_beside`].
    fn focus_input(&mut self, _home: &Home, _cx: &Cx) -> bool {
        false
    }

    /// The text field that has the text cursor while this part has the highlight, if there is
    /// one. The loop drags in it, copies from it, and gives it what another field cut.
    fn field(&mut self) -> Option<&mut Field> {
        None
    }

    /// Gives that field what another one cut, and what went to the clipboard. Ctrl+Y or a paste
    /// comes next.
    fn lend(&mut self, cut: &Cut, clip: &Cut) {
        if let Some(field) = self.field() {
            field.lend(cut, clip);
        }
    }

    fn paste(&mut self, _text: &str, _home: &Home, _cx: &Cx) -> Did {
        Did::Pass
    }

    /// [screen.guard] A private paste can finish only on this request and revision.
    fn private_paste_target(&self) -> Option<&(String, String)> {
        None
    }

    /// A break in transmission can fall inside a word.
    fn paste_fragment(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        self.paste(text, home, cx)
    }

    /// The text that the person's editor saved, after [`Then::Edit`].
    fn edited(&mut self, _text: String, _home: &Home, _cx: &Cx) -> Did {
        Did::Done
    }

    /// The highlight arrived. A tap follows with [`Part::tap`].
    fn enter(&mut self, _from: From, _home: &Home, _cx: &Cx) {}

    /// The highlight left.
    fn leave(&mut self) {}

    /// The terminal pane gained or lost OS window focus.
    fn focus(&mut self, _here: bool, _home: &Home, _cx: &Cx) {}

    /// Change the microphone meter without interrupting dictation.
    fn set_motion(&mut self, _enabled: bool) {}

    /// The highlight or the whole pane has gone to another place, so nobody speaks into this part
    /// any more. An open microphone closes, and the words stay. True when one was open.
    fn hush(&mut self) -> bool {
        false
    }

    /// Ctrl+C, wherever the highlight stands. A spoken answer that would still go out by itself
    /// comes before the prompt. True when there was one, and then it doesn't go out.
    fn interrupt(&mut self, _key: Key) -> bool {
        false
    }

    /// Words came that nobody may send unread, such as the last ones of a voice that failed. The
    /// part says so once, and Enter then waits until they have been on screen for a moment.
    fn misheard(&mut self) -> bool {
        false
    }

    /// Something waits to come back into an empty field, such as a prompt that didn't start.
    fn waits(&self) -> bool {
        false
    }

    /// Nobody has pressed a key for a moment, so what [`Part::waits`] can come back.
    fn put_back(&mut self, _home: &Home, _cx: &Cx) {}

    /// An open list takes the column under the prompt only when the other parts no longer
    /// fit with it. The board belongs to the prompt and adds rows of its own.
    fn open(&self) -> bool {
        false
    }

    /// Whether somebody can speak into this part on this machine.
    fn hears(&self) -> bool {
        false
    }

    /// An unfinished draft or picker must keep the highlight.
    fn has_draft(&self) -> bool {
        false
    }

    /// [screen.restart] A restart would lose these words even if Home saves this part.
    fn has_unsaved_draft(&self) -> bool {
        false
    }

    /// Vapor can't restart now without cutting the person off, such as while they speak.
    fn is_busy(&self) -> bool {
        false
    }

    /// Keep the controls above a manually scrolled page anchored to its visible text.
    fn anchor_choices(&mut self, _visible: Range<usize>, _cx: &Cx) -> bool {
        false
    }

    /// A wheel or tap moved the page. Return true if the arrow
    /// resumed reading on the line immediately beyond the visible edge.
    /// At the top, leave the highlight on the first row and let the part handle Up.
    fn resume_page(&mut self, _key: &str, _nth: usize, _down: bool, _cx: &Cx) -> bool {
        false
    }

    /// The daemon's state changed. Keep the highlight on the same item if it is still there.
    fn changed(&mut self, _home: &Home, _cx: &Cx) {}

    /// A detail the person opened. It takes priority over a passing pointer.
    fn inspected(&self) -> Option<&str> {
        None
    }

    /// More about the item with this key, for the column beside the list. The part returns
    /// every row it has, and the loop scrolls them. `cx` has the width and the rows of that
    /// column. Every tap in it has to name its item, because the highlight may be on another
    /// one.
    fn preview(&self, _key: &str, _home: &Home, _cx: &Cx) -> Vec<Line> {
        Vec::new()
    }

    /// The heading above the preview, such as the title of a session. It is always quiet,
    /// because the highlight stays in the list, and it stays while the preview scrolls.
    fn preview_head(&self, _key: &str, _home: &Home, _cx: &Cx) -> Option<Head> {
        None
    }

    /// The sessions whose last steps the preview of this item shows. The loop asks the daemon
    /// for them, and [`Home::recent`] has them a moment later.
    fn looks_at(&self, _key: &str, _home: &Home) -> Vec<String> {
        Vec::new()
    }

    /// A visible session has an expanded preview in the list itself.
    fn expanded(&self, _key: &str) -> bool {
        false
    }

    /// Closed results come from a separate search and do not appear in Home.sessions.
    fn closed_session(&self, _key: &str) -> Option<&Session> {
        None
    }

    /// Something that the part has to ask for by itself, once, such as what only a wide pane
    /// shows. The loop calls this with every new frame.
    fn wants(&mut self, _home: &Home, _cx: &Cx) -> Option<HomeRequest> {
        None
    }

    /// A word that has just changed by a key, once. A short light stands behind it.
    fn flashes(&mut self, _home: &Home) -> Option<Tap> {
        None
    }

    /// A short summary that opens the full list.
    fn compact(&self, _home: &Home, _cx: &Cx) -> Vec<Line> {
        Vec::new()
    }

    /// What the part shows in a grid. Its [`Part::lines`] aren't on
    /// screen then. The loop decides how many tiles stand side by side, how high they are, and
    /// what scrolls.
    fn tiles(&self, _home: &Home, _cx: &Cx) -> Tiles {
        Tiles::default()
    }

    /// The rows of one tile: at most `cx.rows` of them, each `cx.width` cells wide. There are
    /// 2, 3, or 7 to 15, and with 7 there is room for what the session did last.
    fn tile(&self, _key: &str, _home: &Home, _cx: &Cx) -> Vec<Line> {
        Vec::new()
    }

    /// An arrow key led to this tile, or to the name of a group. It has the highlight from
    /// here on. Only the loop knows what stands beside what, so it takes these keys: the
    /// arrows, Page Up, Page Down, Home, and End.
    fn go_to(&mut self, _key: &str, _home: &Home, _cx: &Cx) {}

    /// The next time after `now` at which the rows change by themselves. Every full minute
    /// draws them again, so ages don't count.
    fn changes_at(&self, _now: Secs) -> Option<Secs> {
        None
    }

    /// The answer to a [`Then::Ask`] from this part. A search that a newer one replaced gets
    /// no answer.
    fn reply(&mut self, _reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        Did::Done
    }

    /// The same answer with its request, for a part that asks for something else before the
    /// last answer came.
    fn reply_to(&mut self, _to: &HomeRequest, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        self.reply(reply, home, cx)
    }

    /// What to keep when Vapor restarts, such as an unsent prompt.
    fn save(&self) -> serde_json::Value {
        serde_json::Value::Null
    }

    fn restore(&mut self, _saved: serde_json::Value) {}
}

// ---- Words that several parts need ----

/// How long ago, as short as it can be: `now`, `4m`, `3h`, or `2d`.
pub fn age(now: Secs, since: Secs) -> String {
    match now.saturating_sub(since) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Printable ASCII has no controls and takes one cell per byte.
pub(crate) fn plain_cells(text: &str) -> bool {
    text.bytes().all(|b| (b' '..=b'~').contains(&b))
}

/// The grid places one grapheme at a time. A font may join two of them,
/// as in Arabic lam and alef, but each still has its own cells.
pub(crate) fn letters(text: &str) -> impl Iterator<Item = (&str, usize)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let (letter, cells) = match rest.as_bytes() {
            // Most of a screen, and quick to tell: only what isn't ASCII can join such a letter.
            [b' '..=b'~'] => (rest, 1),
            [b' '..=b'~', next, ..] if next.is_ascii() => (&rest[..1], 1),
            _ => {
                let letter = rest.graphemes(true).next()?;
                (letter, unicode_width::UnicodeWidthStr::width(letter))
            }
        };
        rest = &rest[letter.len()..];
        Some((letter, cells))
    })
}

/// The number of cells that the grid uses for this text.
pub trait CellWidth {
    fn width(&self) -> usize;
}

impl CellWidth for str {
    fn width(&self) -> usize {
        let (mut rest, mut all) = (self, 0);
        loop {
            // Most of a text takes a cell for each byte. Only the last of these letters can join
            // what follows.
            let plain = rest.bytes().take_while(|b| (b' '..=b'~').contains(b));
            let plain = plain.count();
            if plain == rest.len() {
                return all + plain;
            }
            let apart = plain.saturating_sub(1);
            let Some((letter, cells)) = letters(&rest[apart..]).next() else {
                return all + plain;
            };
            all += apart + cells;
            rest = &rest[apart + letter.len()..];
        }
    }
}

/// The text in at most `width` cells, with an ellipsis when some of it is missing.
pub fn cut(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.len() <= width && plain_cells(text) {
        return text.to_owned();
    }
    // Remember the last break that leaves a cell for the ellipsis. A word
    // that fits exactly gets to use that cell too.
    let mut end = 0;
    let mut used = 0;
    for (g, cells) in letters(text) {
        used += cells;
        if used > width {
            return format!("{}…", text[..end].trim_end());
        }
        if used < width {
            end += g.len();
        }
    }
    text.into()
}

/// The whole text in rows of at most `width` cells. It breaks at spaces, and inside a word
/// only when the word is longer than a row. A row that continues the one above starts with
/// `hang` spaces, which shows that a command goes on.
pub fn wrap(text: &str, width: usize, hang: usize) -> Vec<String> {
    let rows = flow(text, width, hang).into_iter();
    rows.map(|(row, _)| row).collect()
}

/// The rows of [`wrap`], each with how it goes on from the one above. Whoever selects some of them
/// gets the lines of the text back.
pub fn flow(text: &str, width: usize, hang: usize) -> Vec<(String, Join)> {
    let width = width.max(1);
    let hang = hang.min(width.saturating_sub(2));
    let mut rows = Vec::new();
    for paragraph in text.lines() {
        if paragraph.len() <= width && plain_cells(paragraph) {
            rows.push((paragraph.trim_end().to_owned(), Join::Line));
            continue;
        }
        let expanded;
        let mut rest = if paragraph.contains('\t') {
            expanded = paragraph.replace('\t', "    ");
            expanded.as_str()
        } else {
            paragraph
        };
        let mut row = String::new();
        let mut join = Join::Line;
        let mut used = 0;
        let mut words = false;
        let mut gap = "";
        while let Some(first) = rest.chars().next() {
            let space = first.is_whitespace();
            let end = rest.find(|c: char| c.is_whitespace() != space);
            let (run, tail) = rest.split_at(end.unwrap_or(rest.len()));
            rest = tail;
            if space {
                gap = run;
                continue;
            }
            let cells = run.width();
            // The word and its gap have already been measured separately.
            // They only need individual graphemes to split across rows.
            let total = used + gap.width() + cells;
            if total <= width {
                row.push_str(gap);
                row.push_str(run);
                used = total;
                words = true;
                gap = "";
                continue;
            }
            if words && cells <= width - hang {
                rows.push((std::mem::replace(&mut row, " ".repeat(hang)), join));
                join = Join::Space;
                used = hang;
                gap = "";
            }
            for (g, cells) in letters(gap).chain(letters(run)) {
                if used + cells > width && used > hang {
                    // Whoever copies the row gets it without the blank at its end.
                    let blank = g.trim().is_empty() || words && row.ends_with(' ');
                    rows.push((std::mem::replace(&mut row, " ".repeat(hang)), join));
                    join = if blank { Join::Space } else { Join::Word };
                    used = hang;
                }
                row.push_str(g);
                used += cells;
            }
            words = true;
            gap = "";
        }
        rows.push((row, join));
    }
    if rows.is_empty() {
        rows.push(Default::default());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_command_breaks_at_its_spaces_and_shows_that_it_goes_on() {
        assert_eq!(
            wrap("./scripts/rotate-keys.sh --env staging --dry-run", 34, 2),
            ["./scripts/rotate-keys.sh --env", "  staging --dry-run"]
        );
        assert_eq!(wrap("a\n\n  b", 9, 0), ["a", "", "  b"]);
        assert_eq!(wrap("say abcdefghij", 6, 0), ["say ab", "cdefgh", "ij"]);
        assert_eq!(wrap("", 9, 0), [""]);
    }

    #[test]
    fn a_ligature_across_two_letters_still_needs_both_cells() {
        for pair in ["لا", "א\u{200d}ל"] {
            let text = pair.repeat(30);
            assert_eq!(Piece::new(Tone::Title, &text).width(), 60);
            assert_eq!(cut(&text, 5), format!("{pair}{pair}…"));
            assert_eq!(wrap(&format!("ab {pair}"), 4, 0), ["ab", pair]);
        }
    }

    #[test]
    fn a_heading_keeps_its_name_when_its_other_words_have_no_room() {
        let head = |width| {
            let word = |text, rank, short| Token::new(Tone::Text, text).or(rank, short);
            let left = vec![
                word("5 working", 10, "5"),
                word("1 done", 5, "").tap("done"),
            ];
            let head = Head::of(Which::Sessions).left(left);
            let rows = head
                .right(vec![word("/ find", 1, "")])
                .rows(width, false, true);
            assert_eq!(rows.len(), 1);
            rows[0].text()
        };
        assert_eq!(head(60), "◎ Sessions · 5 working · 1 done  / find");
        assert_eq!(head(40), "◎ Sessions · 5 working · 1 done");
        assert_eq!(head(30), "◎ Sessions · 5 working");
        assert_eq!(head(20), "◎ Sessions · 5");
    }

    // [screen.select] Copying joins a soft break differently from a newline.
    #[test]
    fn complete_runs_keep_indent_and_the_break_before_the_next_word() {
        let text = "  go  \r\n      \n\tok  new\n鍵 e\u{301}  👩‍🚀";
        let rows = flow(text, 6, 2);
        assert_eq!(
            rows,
            [
                ("  go".into(), Join::Line),
                (String::new(), Join::Line),
                ("    ok".into(), Join::Line),
                ("  new".into(), Join::Space),
                ("鍵 e\u{301}".into(), Join::Line),
                ("  👩‍🚀".into(), Join::Space),
            ]
        );
        assert_eq!(flow(" abc  ", 6, 0), flow(" abc  ", 5, 0));
        assert_eq!(cut(" abc  ", 6), " abc  ");
    }

    #[test]
    fn text_is_cut_only_when_it_does_not_fit() {
        assert_eq!(cut("Rotate the keys", 15), "Rotate the keys");
        assert_eq!(cut("Rotate the keys", 11), "Rotate the…");
        assert_eq!(cut("鍵を回す", 5), "鍵を…");
        assert_eq!(cut("abc", 0), "");
    }

    #[test]
    fn ages_are_short() {
        let ages: Vec<_> = [0, 59, 60, 3599, 3600, 86_399, 86_400 * 3]
            .into_iter()
            .map(|s| age(1_000_000, 1_000_000 - s))
            .collect();
        assert_eq!(ages, ["now", "now", "1m", "59m", "1h", "23h", "3d"]);
        assert_eq!(age(5, 9), "now", "a clock that went back");
    }

    proptest! {
        #[test]
        fn wrapping_keeps_every_letter_and_the_width(
            text in r"[a-z./ \n鍵é👩‍🚀-]{0,120}",
            width in 2usize..40,
            hang in 0usize..4,
        ) {
            let rows = wrap(&text, width, hang);
            let letters = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            prop_assert_eq!(letters(&rows.concat()), letters(&text));
            for row in &rows {
                prop_assert!(row.width() <= width, "{row:?} is wider than {width}");
            }
        }

        /// Only the number of blanks between two words can change, and those at the end of a line.
        #[test]
        fn the_rows_of_a_text_give_its_lines_back(
            text in r"[a-z./ \n鍵é👩‍🚀-]{0,120}",
            width in 2usize..40,
            hang in 0usize..4,
        ) {
            let mut lines: Vec<String> = Vec::new();
            for (row, join) in flow(&text, width, hang) {
                // A copy leaves out the blanks at the end of a row.
                let row = row.trim_end_matches(' ');
                match (join, lines.last_mut()) {
                    (Join::Line, _) => lines.push(row.to_owned()),
                    (join, line) => {
                        let line = line.expect("only a line can go on");
                        line.push_str(if join == Join::Space { " " } else { "" });
                        line.push_str(row.trim_start_matches(' '));
                    }
                }
            }
            let indent = |line: &str| line.len() - line.trim_start().len();
            let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
            let given: Vec<_> = if text.is_empty() { vec![""] } else { text.lines().collect() };
            prop_assert_eq!(lines.len(), given.len());
            for (back, line) in lines.iter().zip(given) {
                prop_assert_eq!(words(back), words(line));
                // An indent that leaves no room for a letter can't stay whole.
                if !line.trim().is_empty() && indent(line) + 2 <= width {
                    prop_assert_eq!(indent(back), indent(line));
                }
            }
        }

        /// Plain letters take a shorter way. It must not change what belongs together, also beside
        /// marks, joiners, flags, parts of a syllable, and line ends.
        #[test]
        fn plain_letters_are_those_of_unicode(
            text in r"([a-z0-9#* ~\r\n\t\x00\x7f]|[\x{20e3}\x{301}\x{200d}\x{fe0f}\x{600}\x{903}\x{e33}\x{94d}]|[鍵éक가가🇧🇷👩🚀☺]){0,24}",
        ) {
            let width = unicode_width::UnicodeWidthStr::width;
            let whole: Vec<_> = text.graphemes(true).map(|g| (g, width(g))).collect();
            prop_assert_eq!(text.width(), whole.iter().map(|(_, cells)| cells).sum::<usize>());
            prop_assert_eq!(letters(&text).collect::<Vec<_>>(), whole);
        }

        #[test]
        fn cut_text_fits(text in r"[a-z 鍵é👩‍🚀]{0,60}", width in 0usize..40) {
            prop_assert!(cut(&text, width).width() <= width);
        }
    }
}
