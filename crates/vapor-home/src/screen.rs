// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the screen shows, and what each key, tap, and daemon event does to it.
//!
//! It never waits, writes, or reads a clock. The loop in `run.rs` tells it the time, carries
//! out its [`Effect`]s, and draws its [`Frame`]s.

use crate::columns::{Columns, HIGH, Height, Wall};
use crate::fit::{self, Token};
use crate::keys::Input;
use crate::layout::{self, Frame, Margins, Region, Row, Scroll, Stack};
use crate::link::FromDaemon;
use crate::run::Exit;
use crate::saved::{Saved, SavedLook};
use crate::targets::{self, HOLD, Hit, Since, Targets};
use crate::view::{
    CHOICE, Code, Cx, Did, Foot, Form, From, HEAD, Head, Join, Key, LIST, Line, Part, Piece,
    ScrollBy, Then, Tiles, Tone, Which, cut, flow,
};
use crate::{controls, first_run, missions, prompt, queue, sessions, usage};
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use vapor_proto::home::{
    Home, HomeChange, HomeEvent, HomeReply, HomeRequest, Need, NeedKind, Outlook, Reply, Secs,
    SessionState, Target, Update,
};

mod activity;
#[cfg(feature = "desktop")]
pub mod desktop;
mod detail;
mod feed;
mod grids;
mod help;
mod idle;
mod inbox;
mod letters;
mod links;
mod question;
mod reading;
mod sections;
pub(crate) mod selection;
mod tabs;

/// The parts from top to bottom. Each stands at the number of its [`Which`].
pub type Parts = [Box<dyn Part>; 6];

const NAMES: [&str; 6] = [
    "prompt",
    "queue",
    "sessions",
    "missions",
    "first_run",
    "usage",
];
const ALL: [Which; 6] = [
    Which::Prompt,
    Which::Queue,
    Which::Sessions,
    Which::Missions,
    Which::Setup,
    Which::Usage,
];
/// Words that a reply brought stay this long, also while the person types on.
const READ: u64 = 1_000;
/// What sessions say changes all the time. Nobody reads faster than this.
const WORDS: u64 = 250;
/// While the person works somewhere else, the screen may be hidden, or on a second display.
const GLANCE: u64 = 2_000;
/// The daemon hears which sessions are in view once that has stayed the same for so long.
const LOOK: u64 = 100;
/// From this height on, a line stands above the last row, and from the other one on, the
/// screen has a last row for the words of the [`Foot`].
const FOOT: [u16; 2] = [12, 6];
/// From this height on, headings can take three rows.
const TALL: u16 = 38;
/// The rows of most requests.
const ASKED: usize = 5;
/// From this width on, a row has room for the names of keys, such as `Shift+Tab`.
const KEY_NAMES: u16 = 63;
/// Rows that the sessions keep while the others want more: four of them, and the count of the
/// rest.
const SOME: usize = 5;
/// From [`HIGH`] rows on, this many of them stay free for a request.
const REQUEST: usize = 7;
/// The count at the foot of a list leads out of it to the first request.
const HIDDEN_COUNT: &str = "needs-you";
const END_PASTE: &str = "end-paste";

/// A carriage return arrives as Enter and a line feed as Ctrl+J.
fn pasted_letter(input: &Input) -> Option<char> {
    let Input::Key(key) = input else {
        return None;
    };
    match key.code {
        Code::Enter => Some('\r'),
        Code::Tab => Some('\t'),
        Code::Char('j') if key.ctrl => Some('\n'),
        _ => key.letter(),
    }
}

/// The parts that ship.
pub fn parts() -> Parts {
    with_prompt(prompt::Prompt::default())
}

pub(crate) fn with_prompt(prompt: prompt::Prompt) -> Parts {
    [
        Box::new(prompt),
        Box::<queue::Queue>::default(),
        Box::<sessions::Sessions>::default(),
        Box::<missions::Missions>::default(),
        Box::<first_run::FirstRun>::default(),
        Box::<usage::Usage>::default(),
    ]
}

/// What the loop has to do outside the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send this request. The reply carries the number.
    Ask(u64, HomeRequest),
    /// Open this text in the person's editor for this part.
    Edit(Which, String),
    /// Open a draft in the person's browser. Nothing is submitted.
    Bug,
    /// The person chose Open after reviewing this address.
    OpenLink(u64, crate::markdown::WebLink),
    /// A change of the daemon's state went missing, so the feed has to start again.
    Reopen,
    /// Something started from the prompt.
    Started,
    /// The words from this cell on have just changed, this many cells wide.
    Flash((u16, u16), u16),
    /// Put this text on the person's clipboard.
    Copy(String),
    End(Exit),
}

/// A daemon that restarts is back before this, and then nothing has to move.
const PATIENCE: u64 = 3_000;

/// Why the daemon doesn't answer.
#[derive(Debug)]
struct Away {
    words: String,
    stuck: bool,
    /// When to say so. Nothing once the words are on screen.
    say_at: Option<u64>,
}

/// Only a snapshot can start a live queue. The first frame can come from disk.
#[derive(PartialEq, Eq)]
enum LiveNeeds {
    Waiting,
    Changed,
    Reported,
}

fn client_form(need: &Need) -> bool {
    need.kind == NeedKind::Permission
        || need.seen.starts_with("question-")
        || need.decision.is_some()
}

// [queue.unsure] Keep the identity for drafts, but a command, the line the
// session waits on, and its controls all require a live feed.
fn hide_client_forms(needs: &mut [Need]) {
    for need in needs.iter_mut().filter(|n| client_form(n)) {
        if need.decision.is_some() && vapor_proto::below::pane_draft(&need.seen) {
            need.seen = need.review_seen().to_owned();
        }
        need.decision = None;
        need.kind = NeedKind::CheckSession;
        (need.text, need.detail) = (String::new(), None);
        (need.held, need.reply) = (None, Reply::Pane);
    }
}

/// A part, and the key of the lines that belong to one of its items.
type Item = (Which, String);
/// The inputs that arrived together with this one. A single type keeps a single copy of all that
/// happens to an input in the program.
type More<'a> = std::iter::Peekable<std::vec::Drain<'a, Input>>;

/// The column beside the list. A pointed or selected item takes the place of the feed.
#[derive(Debug, Default)]
struct Side {
    feed: feed::Feed,
    /// The item that the pointer came to last, of those that have more. A key forgets it.
    pointed: Option<Item>,
    shown: Option<Item>,
    /// Opening a mission replaces its preview with the actions for that mission.
    detail: bool,
    /// The same, but for the choice of a model, which has the column only while it is open.
    kept: Option<Item>,
    /// The session started from the prompt, until the feed lists it or the person moves on.
    start: Option<String>,
    scroll: Scroll,
}

/// One independently scrollable section of the work list.
#[derive(Debug, Default)]
struct Grid {
    area: Range<u16>,
    body: Range<u16>,
    wall: Wall,
    /// Only the cards measured near the viewport. Never keep their text or targets.
    heights: HashMap<String, grids::CardHeight>,
    scroll: Scroll,
    /// Index and top of the first visible card, even while the grid is hidden.
    first: Option<(usize, usize)>,
    /// The tile with the highlight, with its column and its row. If it goes away, the highlight
    /// goes to what stands there then.
    at: Option<(String, u16, usize)>,
}

/// The sessions whose words the daemon sends.
#[derive(Debug, Default)]
struct Look {
    wanted: InView,
    /// What this feed was asked for.
    sent: Option<InView>,
    /// A full refresh on the same feed may need to stop the previous look.
    reset: bool,
    due: Option<u64>,
}

/// The sessions in view, each one in one of the lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct InView {
    drafts: Vec<String>,
    detail: bool,
    /// Those whose last words are in view, too, in a tile or in the preview.
    sessions: Vec<String>,
    rows: Vec<String>,
}

impl InView {
    fn selected(&self) -> Option<&str> {
        self.sessions
            .first()
            .filter(|_| self.detail)
            .map(String::as_str)
    }

    const fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.rows.is_empty() && self.drafts.is_empty()
    }
}

/// Words in the place of the choice line.
#[derive(Debug)]
struct Said {
    key: &'static str,
    words: String,
    /// An instruction to continue in another window belongs to this request.
    window: Option<(String, String)>,
    /// A reply needs time to read. Other words go with the next key.
    reply: Option<Since>,
}

struct PasteNotice {
    stopped: bool,
    private: Option<(String, String)>,
    discarded: bool,
    // A late tap can still be aimed at the warning. The last lines of the
    // paste can move it, and the confirmation can take fewer rows.
    rows: Vec<(u16, std::ops::Range<u16>)>,
}

pub struct Screen {
    replies: detail::Replies,
    parts: Parts,
    home: Home,
    /// `home` came from the daemon or from the last run. Before that, only setup knows
    /// anything.
    known: bool,
    focus: Which,
    /// When the prompt got the highlight back without the person asking for it.
    prompt_returned: Option<Since>,
    /// Since when somebody could read a prompt that came back because it didn't start.
    came_back: Option<Since>,
    /// The loop holds the first part of a key or a paste.
    more_comes: bool,
    /// Since when words are on screen that nobody may send unread. See [`Part::misheard`].
    unread: Option<Since>,
    /// The open list, where it began, and whether it needed the whole column.
    open: Option<Which>,
    list_at: Option<usize>,
    alone: bool,
    board: bool,
    /// The Rex block that shows this screen.
    block: Option<String>,
    live_needs: LiveNeeds,
    pub(crate) rex_needs: crate::run::needs::RexNeeds,
    activity: activity::Activity,
    cols: u16,
    rows: u16,
    now: Secs,
    utc_offset: i32,
    /// The terminal shows pictures.
    pictures: bool,
    ms: u64,

    said: Option<Said>,
    /// The request and evidence revision that owned the paste at its opening marker.
    buffered_paste: Option<(String, String)>,
    paste_notice: Option<PasteNotice>,
    update_until: Option<u64>,
    away: Option<Away>,
    /// Ctrl+C was the last key, on an empty prompt.
    quitting: bool,
    /// The person has done something since the highlight last moved by itself, so it stays
    /// where it is.
    touched: bool,
    /// When Enter or a tap was the last thing the person did.
    pressed: Option<u64>,
    /// The last tap, for a second one on the same spot.
    tapped: Option<(u64, Hit)>,
    selection: selection::Selection,
    /// Until then, events of the daemon wait here.
    still_until: u64,
    last_key: u64,
    /// Letters that may still be the start of a sentence.
    letters: letters::Letters,
    searching: bool,
    held: VecDeque<FromDaemon>,
    /// A change went missing. Later ones don't fit until the feed starts again.
    missed: bool,
    asked: HashMap<u64, Asked>,
    asked_so_far: u64,
    #[cfg(feature = "desktop")]
    desktop_delivery: Option<desktop::delivery::Ticket>,
    #[cfg(feature = "desktop")]
    desktop_pin: Option<desktop::Pin>,
    #[cfg(feature = "desktop")]
    desktop_browser: Option<(String, vapor_core::browser::Browser)>,
    #[cfg(feature = "desktop")]
    desktop_reader_epoch: u64,
    #[cfg(feature = "desktop")]
    desktop_visits: desktop::visits::Book,
    effects: Vec<Effect>,

    tab: Option<Which>,
    folds: [bool; 6],
    columns: Columns,
    scroll: Scroll,
    side: Side,
    tiles: Grid,
    missions: Grid,
    /// Focus before entering the right column.
    back: Option<Which>,
    /// The cell under the pointer. A key forgets it, because it means the highlight.
    pointer: Option<(u16, u16)>,
    /// Rows of text that the prompt may show, and rows that the parts under it have.
    prompt_rows: u16,
    room: u16,
    /// The last rows of the pane, which belong to no part.
    foot_rows: u16,
    /// Headings take three rows.
    tall: bool,
    /// What each closed part may take.
    rooms: [Option<u16>; 6],
    /// Keep the other parts in their usual form while one list changes length.
    closed: Option<[Option<u16>; 6]>,
    frame: Frame,
    targets: Targets,
    /// The frame that the person saw before this one, and what a tap on it was about.
    before: Option<(Frame, Targets)>,
    /// When the terminal took this frame.
    shown_at: Option<u64>,
    /// Something changed since the last frame, and whether the daemon was the cause.
    stale: bool,
    help: Option<help::Help>,
    inbox: Option<sessions::replies::Inbox>,
    links: Option<links::Links>,
    by_daemon: bool,
    /// A new second has begun since the last frame, and that alone can move rows.
    ticked: bool,
    look: Look,
    /// When words of sessions were drawn last, and when the newest ones are.
    words_at: u64,
    words_due: Option<u64>,
    /// The terminal lost the focus, and nothing that the person did has come since.
    elsewhere: bool,
    idle: idle::Idle,
    reveal: question::Reveal,
}

#[derive(Debug)]
struct Asked {
    part: Which,
    request: HomeRequest,
}

impl Screen {
    pub fn new(mut parts: Parts, saved: Option<Saved>, block: Option<String>) -> Self {
        let mut home = None;
        let mut resume = None;
        let mut focus = Which::Prompt;
        let mut came_back = None;
        if let Some(saved) = saved {
            if saved.parts.get("unread_prompt").and_then(|v| v.as_bool()) == Some(true) {
                came_back = Some(Since::Pending);
            }
            if let Some(name) = saved.parts.get("focus").and_then(|v| v.as_str())
                && let Some(i) = NAMES.iter().position(|n| *n == name)
            {
                focus = ALL[i];
            }
            home = saved.home;
            for (name, value) in saved.parts {
                if let Some(i) = NAMES.iter().position(|n| *n == name) {
                    if i == Which::Prompt as usize {
                        resume = prompt::resume(&value);
                    }
                    parts[i].restore(value);
                }
            }
        }
        let mut screen = Self {
            replies: detail::Replies::default(),
            parts,
            known: home.is_some(),
            home: home.unwrap_or_else(Home::empty),
            focus,
            prompt_returned: None,
            came_back,
            more_comes: false,
            unread: None,
            open: None,
            list_at: None,
            alone: false,
            board: false,
            block,
            live_needs: LiveNeeds::Waiting,
            rex_needs: Default::default(),
            activity: activity::Activity::default(),
            cols: 80,
            rows: 24,
            now: 0,
            utc_offset: 0,
            pictures: false,
            ms: 0,
            said: None,
            buffered_paste: None,
            paste_notice: None,
            update_until: None,
            away: None,
            quitting: false,
            touched: focus != Which::Prompt,
            pressed: None,
            tapped: None,
            selection: selection::Selection::default(),
            still_until: 0,
            last_key: 0,
            letters: letters::Letters::default(),
            searching: false,
            held: VecDeque::new(),
            missed: false,
            asked: HashMap::new(),
            asked_so_far: 0,
            #[cfg(feature = "desktop")]
            desktop_delivery: None,
            #[cfg(feature = "desktop")]
            desktop_pin: None,
            #[cfg(feature = "desktop")]
            desktop_browser: None,
            #[cfg(feature = "desktop")]
            desktop_reader_epoch: 0,
            #[cfg(feature = "desktop")]
            desktop_visits: Default::default(),
            effects: Vec::new(),
            tab: None,
            folds: [false; 6],
            columns: Columns::one(80),
            scroll: Scroll::default(),
            side: Side::default(),
            tiles: Grid::default(),
            missions: Grid::default(),
            back: None,
            pointer: None,
            prompt_rows: 1,
            room: 1,
            rooms: [None; 6],
            foot_rows: 0,
            tall: false,
            closed: None,
            frame: Frame::empty(80),
            targets: Targets::default(),
            before: None,
            shown_at: None,
            stale: true,
            help: None,
            inbox: None,
            links: None,
            by_daemon: false,
            ticked: false,
            look: Look::default(),
            words_at: 0,
            words_due: None,
            elsewhere: false,
            reveal: question::Reveal::default(),
            idle: idle::Idle::default(),
        };
        if screen.known {
            // The saved lists can be on screen before the first live snapshot.
            for which in [Which::Sessions, Which::Missions] {
                let cx = screen.cx(which);
                screen.parts[which as usize].changed(&screen.home, &cx);
            }
        }
        if screen.known && focus == Which::Queue {
            // Check the version before the first key, even before a fresh feed arrives.
            let cx = screen.cx(focus);
            screen.parts[focus as usize].changed(&screen.home, &cx);
        }
        if let Some(request) = resume {
            screen.ask(Which::Prompt, request);
        }
        screen
    }

    /// The terminal shows pictures. That is known before the first frame, unless this is the
    /// first start in it.
    pub fn show_pictures(&mut self, on: bool) {
        if self.pictures != on {
            self.pictures = on;
            self.tiles.heights.clear();
            self.missions.heights.clear();
            self.stale = true;
        }
    }

    /// The time on the wall. The parts count in seconds with it, so the loop tells it before
    /// anything else.
    pub fn clock(&mut self, now: Secs, utc_offset: i32) {
        if (now, utc_offset) != (self.now, self.utc_offset) {
            (self.now, self.utc_offset) = (now, utc_offset);
            self.ticked = true;
        }
    }

    /// The second in which the rows change by themselves: the next full minute, or before that
    /// when a part says so.
    pub fn changes_at(&self) -> Secs {
        let parts = self.parts.iter();
        let next = parts.filter_map(|part| part.changes_at(self.now));
        let next = next.filter(|at| *at > self.now);
        next.fold(self.now + 60 - self.now % 60, Secs::min)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.activity = activity::Activity::default();
        // Text has other rows on another width, so the place where the person read is gone. The
        // list in setup is still read from its top.
        let top = self.open == Some(Which::Setup) && self.scroll.offset == 0;
        self.scroll.free &= cols == self.cols || top;
        self.scroll.tapped = None;
        if (self.cols, self.rows) != (cols, rows) {
            self.reveal.cancel();
            if let Some(inbox) = &mut self.inbox {
                inbox.shown = None;
            }
            self.list_at = None;
            self.closed = None;
        }
        self.tiles.scroll.free &= cols == self.cols;
        self.missions.scroll.free &= cols == self.cols;
        self.side.scroll.free &= cols == self.cols;
        (self.cols, self.rows) = (cols, rows);
        self.keep_focus();
        self.resized();
        self.stale = true;
    }

    pub(crate) const fn connected(&self) -> bool {
        self.away.is_none()
    }

    /// Take the last accepted queue once per frame, even if the list is out of view.
    pub(crate) fn rex_report(&mut self, ms: u64) -> Option<String> {
        if self.block.is_none() || self.live_needs != LiveNeeds::Changed {
            return None;
        }
        self.live_needs = LiveNeeds::Reported;
        self.rex_needs.publish(&self.home.needs, ms, self.elsewhere)
    }

    /// The person works in another window or pane, as far as the terminal says.
    pub(crate) const fn elsewhere(&self) -> bool {
        self.elsewhere
    }

    /// When something that waits may change the screen, or has to be asked for. What the daemon
    /// says waits while the person types.
    pub fn wake_at(&self) -> Option<u64> {
        // A full backlog can interrupt the feed after the terminal drew
        // its last frame. Retire the controls before another event arrives.
        if !self.effects.is_empty() || self.missed && self.stale {
            return Some(0);
        }
        let held = self.held.front().map(|_| 0);
        let away = self.away.as_ref().and_then(|away| away.say_at);
        let daemon = held.or(away).map(|at| at.max(self.still_until));
        let all = [
            daemon,
            self.side.feed.wake_at(),
            self.idle.wake_at(),
            self.reveal.wake_at(),
            self.update_until,
            self.words_due.map(|due| due.max(self.still_until)),
            self.look.due,
            self.letters.wake_at(),
            self.selection.wake_at(),
            self.prompt_due(),
        ]
        .into_iter();
        all.flatten().min()
    }

    pub fn effects(&mut self) -> Vec<Effect> {
        // The first feed includes updates for offscreen cards. Pruning
        // them can change a wrapped card's height and move the scrollbar.
        // The terminal can settle that request before the first paint.
        // Once shown, leave the grid intact through the person's action.
        let first_grid = self.live_needs != LiveNeeds::Waiting
            && self.look.sent.is_none()
            && self.shown_at.is_none()
            && !self.stale
            && !self.tiles.wall.places.is_empty();
        if self.look.wanted.detail || first_grid {
            self.send_look();
        }
        std::mem::take(&mut self.effects)
    }

    pub(crate) fn saved_parts(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut parts: serde_json::Map<_, _> = NAMES
            .iter()
            .zip(&self.parts)
            .map(|(name, part)| ((*name).to_owned(), part.save()))
            .filter(|(_, value)| !value.is_null())
            .collect();
        if self.focus != Which::Prompt {
            parts.insert("focus".into(), NAMES[self.focus as usize].into());
        }
        // A restart can fall between putting the draft back and drawing its first frame.
        if self.prompt_unread(self.ms) {
            parts.insert("unread_prompt".into(), true.into());
        }
        parts
    }

    pub(crate) fn paste_stopped(&self) -> bool {
        self.paste_notice.as_ref().is_some_and(|n| n.stopped)
            || self.links.as_ref().is_some_and(|links| links.stopped)
            || self.inbox.as_ref().is_some_and(|inbox| inbox.stopped)
    }

    /// A restart loses these fields. Allow a minute after the last key to
    /// finish using them, since the old feed has already stopped.
    pub(crate) fn restart_at(&self) -> u64 {
        if self.is_busy() {
            return self.ms + 1_000;
        }
        let editing = match self.focus {
            Which::Sessions => self.searching && self.parts[Which::Sessions as usize].open(),
            Which::Prompt if self.board => self
                .lines(Which::Prompt)
                .iter()
                .any(|l| l.key == "folder" && l.cursor.is_some()),
            _ => false,
        };
        let selecting =
            self.selection.goes_on() || self.frame.rows.iter().any(|row| row.selected.is_some());
        // The queue can lose focus when the feed drops. Its private
        // follow-up draft stays in memory until the decision returns.
        let unsaved = self.parts[Which::Queue as usize].has_unsaved_draft();
        if editing || selecting || self.replies.editing() || unsaved {
            self.last_key + 60_000
        } else {
            0
        }
    }

    pub fn save(&mut self, look: Option<SavedLook>) -> Saved {
        let parts = self.saved_parts();
        // What people and agents said to each other stays out of Vapor's files.
        let recent = std::mem::take(&mut self.home.recent);
        let live = std::mem::take(&mut self.home.live);
        // The open reader's history and request times belong to the live feed.
        let fuel = std::mem::take(&mut self.home.fuel);
        let mut home = self.known.then(|| self.home.clone());
        (self.home.recent, self.home.live, self.home.fuel) = (recent, live, fuel);
        if let Some(home) = &mut home {
            // Only a live feed can say which requests the service holds.
            home.wake = Default::default();
            home.update = Update::Quiet;
            hide_client_forms(&mut home.needs);
        }
        for session in home.iter_mut().flat_map(|home| &mut home.sessions) {
            if session.state == SessionState::NeedsYou {
                session.summary.clear();
            }
        }
        if let Some(h) = &mut home {
            h.work.clear();
            h.work_status = Default::default();
        }
        Saved::new(home, parts, look)
    }

    // ---- The parts ----

    /// Neither a subscription login nor a connection is set up.
    fn first_run(&self) -> bool {
        self.home.usage.outlook == Outlook::NotSetUp
            && !crate::picker::has_connections(&self.home)
            && (self.known || !self.lines(Which::Setup).is_empty())
    }

    /// Setup asks what comes before the first session: a login, or what Vapor may do by itself.
    fn starting(&self) -> bool {
        self.first_run() || self.parts[Which::Setup as usize].open()
    }

    /// An open reader can cover the grid. The list must not jump back under the prompt.
    const fn has_tiles(&self) -> bool {
        self.columns.tiles.is_some() || self.columns.side.is_some()
    }

    fn cx(&self, which: Which) -> Cx {
        let Columns { main, side, tiles } = self.columns;
        let own = self
            .in_grid(which)
            .then(|| tiles.unwrap_or_else(|| self.columns.inline()));
        Cx {
            width: own.map_or(main, |(first, _)| first).width,
            rows: match which {
                Which::Prompt => self.prompt_rows,
                _ if own.is_some() => self.grid(which).body.len() as u16,
                _ => self.room,
            },
            room: self.rooms[which as usize],
            tall: self.tall,
            foot: self.foot_rows > 0,
            tiles: self.has_tiles() || own.is_some(),
            // Its heading stands above it, and an empty row under it.
            beside: side
                .filter(|_| tiles.is_some() || which == self.focus)
                .map(|side| {
                    let rows = self.high().saturating_sub(self.head_rows() + 1);
                    (side.width, rows)
                }),
            focused: self.focus == which,
            now: self.now,
            utc_offset: self.utc_offset,
            pictures: self.pictures,
        }
    }

    /// The rows of a part in the column of the prompt.
    pub(crate) fn lines(&self, which: Which) -> Vec<Line> {
        self.lines_in(which, &self.cx(which))
    }

    fn lines_in(&self, which: Which, cx: &Cx) -> Vec<Line> {
        let hidden = match which {
            Which::Prompt | Which::Setup => false,
            Which::Queue if self.focus == Which::Queue => false,
            Which::Usage if self.first_run() => true,
            _ if self.in_grid(which) => true,
            _ => !self.known,
        };
        if hidden {
            return Vec::new();
        }
        let part = &self.parts[which as usize];
        let compact = which == Which::Usage && self.compact_usage();
        let mut lines = if self.folded(which) {
            Vec::new()
        } else if compact {
            let rows = match cx.room {
                // Sessions and missions have their own columns, so the chart only leaves the
                // queue its rows.
                Some(room) if self.has_tiles() => room.clamp(1, 3),
                _ if self.rows >= 28 => 3,
                _ => 1,
            };
            part.compact(&self.home, &Cx { rows, ..*cx })
        } else {
            part.lines(&self.home, cx)
        };
        let head = part.head(&self.home, cx).or_else(|| {
            let head = Head::of(which);
            match which {
                // Before there is a model to choose, Vapor says its name here.
                Which::Prompt => self.first_run().then_some(Head {
                    name: "Vapor",
                    ..head
                }),
                Which::Setup => None,
                // A part that says nothing about its heading gets one with its name.
                _ => (!lines.is_empty()).then_some(head),
            }
        });
        if let Some(head) = head {
            let head = if compact {
                head.tap(usage::COMPACT)
            } else {
                head
            };
            let mut head = self.section_head(
                which,
                head,
                &Cx {
                    tall: cx.tall && !compact,
                    ..*cx
                },
            );
            // Of one row, and of three, this one has the words.
            let words = head.len() / 2;
            head[words].marked =
                cx.focused && !lines.iter().any(|l| l.marked || l.cursor.is_some());
            lines.splice(0..0, head);
        }
        lines
    }

    /// The rows above the foot.
    const fn high(&self) -> u16 {
        self.rows.saturating_sub(self.foot_rows)
    }

    /// The rows of each heading.
    const fn head_rows(&self) -> u16 {
        if self.tall { 3 } else { 1 }
    }

    /// The part has something on screen that can have the highlight.
    fn shows(&self, which: Which) -> bool {
        if self.in_grid(which) {
            let cx = self.cx(which);
            let part = &self.parts[which as usize];
            let Tiles { field, groups, .. } = part.tiles(&self.home, &cx);
            return self.known
                && (!field.is_empty()
                    || groups.iter().any(|g| !g.items.is_empty())
                    || part.head(&self.home, &cx).is_some());
        }
        // Only a list whose short form says something gets any rows. The room of the last frame
        // may have been for more than there is by now.
        let cx = Cx {
            room: None,
            ..self.cx(which)
        };
        let lines = self.lines_in(which, &cx);
        // Without a request, the queue says "All clear" for a moment, and that leads nowhere.
        let clear = which == Which::Queue
            && !self.folded(which)
            && lines.iter().all(|line| line.key == HEAD);
        !(clear || lines.is_empty())
    }

    /// The parts in the order in which the highlight walks through them. Sessions in columns
    /// of their own come last, so that nobody has to pass all of them on the way to a login.
    fn order(&self) -> [Which; 6] {
        let mut order = ALL;
        if self.has_tiles() {
            order[Which::Sessions as usize..].rotate_left(2);
        }
        order
    }

    /// The list that gets the column if space runs out. Of two open ones, prefer the one
    /// with the highlight, or else the one that had it before. A closed part with the
    /// highlight must stay in view.
    fn open_part(&self) -> Option<Which> {
        let beside = |which| self.in_grid(which);
        let opens = |which: &Which| {
            let lists = *which != Which::Prompt && self.known;
            lists && self.on_page(*which) && !beside(*which) && self.parts[*which as usize].open()
        };
        if self.focus != Which::Prompt && !beside(self.focus) {
            return Some(self.focus).filter(opens);
        }
        self.open.into_iter().chain(ALL).find(opens)
    }

    fn sync_open_part(&mut self) -> Option<Which> {
        let open = self.open_part();
        if open != self.open {
            self.list_at = open.and_then(|which| {
                let first = self.frame.rows.iter().find(|r| {
                    let blank = r.spots.is_empty() && r.form == Form::Row;
                    r.region == Region::Main && r.which == which && !blank
                });
                first.map(|r| usize::from(r.y))
            });
            self.open = open;
            self.scroll = Scroll {
                // Setup has the highlight on the button at the end. People read from the top.
                free: open == Some(Which::Setup),
                ..Scroll::default()
            };
        }
        open
    }

    // ---- The frame ----

    fn measure(&mut self) {
        self.columns = if self.help.is_some() {
            Columns::one(self.cols)
        } else if self.first_run() {
            Columns::first(self.cols)
        } else if self.parts[Which::Setup as usize].open() {
            // It has long sentences, and nothing else shows beside it.
            Columns::one(self.cols)
        } else {
            let detail =
                self.replies.open() || self.parts[self.focus as usize].inspected().is_some();
            Columns::home(self.cols, detail)
        };
        self.foot_rows = FOOT.map(|rows| u16::from(self.rows >= rows)).iter().sum();
        self.tab = self.tab_for_width();
        self.foot_rows += self.tab_rows();
        self.tall = self.tab.is_none() && self.has_tall_headings();
    }

    /// Headings take three rows where the sessions still have a few under them while something
    /// needs the person. That it does makes no difference here, and neither does what anything
    /// says, so headings keep their shape.
    fn has_tall_headings(&self) -> bool {
        // Give the setup list the four extra rows on phones. The disclosure
        // about local hints and the Keep button should fit together.
        if self.parts[Which::Setup as usize].open() && self.cx(Which::Setup).narrow() {
            return false;
        }
        // An empty row, two lines, and the name between them.
        const HEADING: usize = 4;
        let logins = self.home.usage.logins.len();
        let lists = [
            ASKED,
            if self.has_tiles() { 0 } else { SOME },
            self.home.missions.len().min(2),
            // The first and the last row are about all of them.
            logins + 2 * logins.min(1),
        ];
        let lists = lists.into_iter().filter(|rows| *rows > 0);
        let rows: usize = lists.map(|rows| HEADING + rows).sum();
        // The prompt has its text and its folder, and no empty row above it.
        self.rows >= TALL && usize::from(self.high()) > HEADING + rows
    }

    /// A host that shows the frame immediately.
    pub fn frame(&mut self) -> &Frame {
        self.prepare();
        self.shown(self.ms);
        &self.frame
    }

    /// The terminal has taken the complete frame.
    pub(crate) fn shown(&mut self, ms: u64) {
        self.targets.shown(ms);
        self.question_shown(ms);
        self.selection.shown(ms);
        // A resize or another page can interrupt the first 400 ms of reading.
        if let Some(mut since) = self.came_back
            && !since.held(ms)
        {
            if self.prompt_in_view() {
                since.show(ms);
            } else {
                since = Since::Pending;
            }
            self.came_back = Some(since);
        }
        if self.links.is_some() {
            self.shown_at.get_or_insert(ms);
            return;
        }
        if self.inbox.is_some() {
            self.shown_at.get_or_insert(ms);
            self.inbox_shown(ms);
            return;
        }
        self.replies.shown(ms);
        self.shown_at.get_or_insert(ms);
        // A paste notice can cover the reply for as long as the paste takes.
        if !self.stale
            && self.paste_notice.is_none()
            && let Some(said) = &mut self.said
            && let Some(since) = &mut said.reply
            && self
                .frame
                .rows
                .iter()
                .any(|r| r.which == Which::Prompt && r.key == said.key)
        {
            since.show(ms);
        }
        if let Some(notice) = &mut self.paste_notice
            && notice.stopped
            && !self.stale
        {
            notice.rows.clear();
            let warning = self
                .frame
                .rows
                .iter()
                .filter(|r| r.which == Which::Prompt && r.key == END_PASTE);
            notice
                .rows
                .extend(warning.map(|r| (r.y, r.margins.from..r.margins.end())));
        }
        let since = [&mut self.prompt_returned, &mut self.unread];
        since.into_iter().flatten().for_each(|since| since.show(ms));
    }

    /// A page can cover the draft and leave the rest of the prompt visible.
    fn prompt_in_view(&self) -> bool {
        self.frame
            .rows
            .iter()
            .any(|r| r.which == Which::Prompt && r.key == "prompt")
    }

    pub(crate) fn more_comes(&mut self, more: bool) {
        self.more_comes = more;
    }

    /// [screen.guard] Until the closing marker or timeout the parser holds
    /// all the text. Only the first read chooses the private destination.
    pub(crate) fn track_paste(&mut self, pending: bool) {
        if !pending {
            self.buffered_paste = None;
        } else if self.buffered_paste.is_none() {
            self.buffered_paste = self.parts[self.focus as usize]
                .private_paste_target()
                .cloned();
        }
    }

    /// [prompt.start] When a prompt that didn't start can come back into the empty box. Out of
    /// view, right after a key, or in the middle of a paste, it would run into what comes next.
    fn prompt_due(&self) -> Option<u64> {
        let waits = self.parts[Which::Prompt as usize].waits()
            && self.prompt_in_view()
            && self.letters.wake_at().is_none()
            && !self.more_comes
            && !self.paste_stopped();
        waits.then(|| self.still_until.max(self.last_key + HOLD))
    }

    /// Lays out the next frame. More keys may come before the terminal sees it.
    pub(crate) fn prepare(&mut self) -> &Frame {
        // What a new second changes came by itself. A key after a pause brings a new second with
        // it, too, and then the changes are the person's own.
        if std::mem::take(&mut self.ticked) && !self.stale {
            (self.by_daemon, self.stale) = (true, true);
        }
        if std::mem::take(&mut self.stale) {
            let by_daemon = self.by_daemon;
            if self.lay_out() {
                self.by_daemon = by_daemon;
                self.lay_out();
            }
        }
        &self.frame
    }

    fn comparing(&self) -> bool {
        self.focus == Which::Queue && self.parts[Which::Queue as usize].inspected().is_some()
    }

    /// [screen.widths] Images can use the cells past the usual reading width.
    /// Keep the lists' scroll offsets and tab selection for the return to Home.
    fn comparison_frame(&self) -> Frame {
        if self.rows == 0 || self.cols < 4 {
            return Frame::empty(self.cols);
        }
        let which = Which::Queue;
        let mut margins = Margins::of(self.cols);
        margins.width = self.cols.saturating_sub(margins.left + 1);
        let last = self.rows - 1;
        let cx = Cx {
            width: margins.width,
            rows: last.saturating_sub(1),
            room: Some(last),
            tall: false,
            foot: true,
            tiles: false,
            beside: None,
            ..self.cx(which)
        };
        let lines = self.lines_in(which, &cx);
        let mut frame = layout::alone(which, lines, margins, last, &mut Scroll::default());
        let Foot { left, right } = self.parts[which as usize].foot(&self.home, &cx);
        let line = Line {
            form: Form::Foot,
            key: "foot".into(),
            ..fit::line(left, right, margins.width)
        };
        frame.foot(Region::Main, margins, last, (which, line));
        frame
    }

    /// Says whether something else is selected of a text to read than before. Only the new rows
    /// show that, and the words about it stand among them, so they need to be laid out once more.
    fn lay_out(&mut self) -> bool {
        for part in &mut self.parts {
            if part.misheard() {
                self.unread = Some(Since::Pending);
            }
        }
        if self.words_due.take().is_some() {
            self.words_at = self.ms;
        }
        self.side.feed.hide();
        self.measure();
        if self.replies.open() && self.links.is_none() && self.columns.side.is_none() {
            let last = std::mem::replace(&mut self.frame, Frame::empty(self.cols));
            self.draw_detail();
            return self.replaced(last);
        }
        if self.links.is_some() {
            // Keep the reader's place while its links are open. The hidden
            // grid and previews no longer need updates.
            let session = self
                .reading_session()
                .filter(|id| self.home.session(id).is_some())
                .map(str::to_owned);
            self.watch_reader(session);
            let frame = self.link_frame();
            let last = std::mem::replace(&mut self.frame, frame);
            return self.replaced(last);
        }
        if self.inbox.is_some() {
            self.watch_reader(None);
            let frame = self.inbox_frame();
            let last = std::mem::replace(&mut self.frame, frame);
            return self.replaced(last);
        }
        if self.comparing() {
            self.watch_reader(None);
            self.side.shown = None;
            let frame = self.comparison_frame();
            let last = std::mem::replace(&mut self.frame, frame);
            return self.replaced(last);
        }
        if let Some(last) = self.prepare_help() {
            self.foot();
            return self.replaced(last);
        }
        let open = self.sync_open_part();
        self.parts[Which::Queue as usize].set_spare_rows(0);
        let mut stack = self.stack(None);
        if matches!(open, None | Some(Which::Queue)) && !self.board && !self.home.needs.is_empty() {
            self.grow_request(&mut stack);
        }
        // A late refusal brings back the answer without taking rows from
        // the prompt. A list the person opened still gets the whole column.
        let returned = open == Some(Which::Queue)
            && self.focus != Which::Queue
            && stack.parts[Which::Queue as usize - 1]
                .1
                .iter()
                .any(|line| line.key == queue::FINISHED);
        self.alone = false;
        if let Some(which) = open
            && !returned
            && self.tab != Some(self.focus)
            && (which == Which::Setup || !self.fits(&mut stack, which))
        {
            let list = stack.parts.swap_remove(which as usize - 1);
            stack = self.stack(Some(list));
            self.alone = true;
        }
        let next = if self.mission_detail() && !self.has_tiles() {
            Frame::empty(self.cols)
        } else {
            stack.place_in(self.columns.main, self.high(), &mut self.scroll)
        };
        let last = std::mem::replace(&mut self.frame, next);
        self.frame.cols = self.cols;
        // The highlight may move on to another tile here, and the foot is about where it stands.
        self.draw_grids();
        self.foot();
        self.draw_tabs();
        if self.replies.open() {
            // The search can stay visible, but only the reply owns the cursor.
            for row in &mut self.frame.rows {
                (row.cursor, row.selected) = (None, None);
            }
            self.draw_detail();
        } else {
            self.beside();
        }
        self.want();
        let ended = self.replaced(last);
        if let Some(tap) = self.parts[Which::Prompt as usize].flashes(&self.home) {
            let mut rows = self.frame.rows.iter();
            let spot = rows.find_map(|row| {
                let mut spots = row.spots.iter();
                let spot = spots.find(|spot| spot.tap.as_ref() == Some(&tap))?;
                Some(((spot.x, row.y), spot.width))
            });
            let flash = spot.map(|(from, cells)| Effect::Flash(from, cells));
            self.effects.extend(flash);
        }
        ended
    }

    /// The frame is laid out in the place of the last one. If the person saw that one, a tap can
    /// be about it. Says whether what was selected is gone with it.
    fn replaced(&mut self, last: Frame) -> bool {
        let ended = self.reread();
        let targets = self.targets.prepare(&self.frame, self.by_daemon);
        self.by_daemon = false;
        // A quick click that waits for the button to go up is about the frame before its press.
        let keeps = |shown| self.before.is_some() && self.selection.waits_since(shown, self.ms);
        if self.shown_at.take().is_some_and(|shown| !keeps(shown)) {
            self.before = Some((last, targets));
        }
        ended
    }

    /// The frame before this one, if the person hadn't seen this one yet at that time.
    fn unseen(&self, arrived: u64) -> Option<&(Frame, Targets)> {
        let unseen = self.shown_at.is_none_or(|at| arrived < at);
        self.before.as_ref().filter(|_| unseen)
    }

    /// The frame that the person saw at that time, and what a tap there did.
    fn seen(&self, arrived: u64) -> (&Frame, &Targets) {
        let before = self.unseen(arrived).map(|(f, t)| (f, t));
        before.unwrap_or((&self.frame, &self.targets))
    }

    /// Lays out what has changed. The person saw the rows as they were before a new second, so it
    /// moves them only after what they do.
    fn catch_up(&mut self) {
        let ticked = std::mem::take(&mut self.ticked);
        self.prepare();
        self.ticked = ticked;
    }

    /// [queue.first] Spend empty space above Usage on the request. Inline grids draw into
    /// that same space after the stack, so keep a heading and a few rows for each.
    fn grow_request(&mut self, stack: &mut Stack) {
        let queue = Which::Queue as usize;
        if !queue::can_grow(&stack.parts[queue - 1].1) {
            return;
        }
        let mut used = stack.measure(Which::Queue, None);
        if !self.has_tiles() && self.in_grid(Which::Sessions) {
            for which in [Which::Sessions, Which::Missions] {
                if self.on_page(which) && self.shows(which) {
                    used +=
                        usize::from(self.head_rows()) + if self.folded(which) { 0 } else { SOME };
                }
            }
        }
        let spare = usize::from(self.high()).saturating_sub(used);
        if spare > 0 {
            self.parts[queue].set_spare_rows(spare);
            stack.parts[queue - 1].1 = self.lines(Which::Queue);
        }
    }

    /// Use shorter forms below the list before moving it up into the spare rows. Rows without
    /// an item, such as a curve, give way for that. An item goes only when the pane is full.
    fn fits(&mut self, stack: &mut Stack, which: Which) -> bool {
        let rows = usize::from(self.high());
        let mut used = stack.measure(which, self.list_at);
        for i in (0..stack.parts.len()).rev() {
            let part = stack.parts[i].0;
            if part == which || !self.on_page(part) {
                continue;
            }
            let below = part as usize > which as usize;
            let spare = if below {
                stack.space.unwrap_or_default()
            } else {
                0
            };
            let moves = (used + spare).saturating_sub(rows);
            if moves == 0 {
                break;
            }
            let lines = &mut stack.parts[i].1;
            let room = &mut self.rooms[part as usize];
            let extra = lines.iter().filter(|line| line.key.is_empty()).count();
            let over = used.saturating_sub(rows).max(moves.min(extra));
            if room.is_some() && over > 0 {
                let own = lines.len() - heading(lines);
                *room = u16::try_from(own.saturating_sub(over)).ok();
                *lines = self.lines(part);
                used = stack.measure(which, self.list_at);
            }
        }
        used <= rows
    }

    /// Try all the parts with the usual prompt first. Only a list that doesn't fit
    /// needs the short prompt, fixed headings, and the count of hidden requests.
    fn stack(&mut self, only: Option<(Which, Vec<Line>)>) -> Stack {
        self.rooms = [None; 6];
        let narrow = self.cx(Which::Prompt).narrow();
        let rows = usize::from(self.high());

        self.prompt_rows = if only.is_some() {
            1
        } else {
            (self.rows / 3).max(1)
        };
        let mut head = self.lines(Which::Prompt);
        // A tall board takes rows from a long prompt.
        let over = (head.len() + 1).saturating_sub(rows);
        if over > 0 && self.prompt_rows > 1 {
            let over = u16::try_from(over).unwrap_or(u16::MAX);
            self.prompt_rows = self.prompt_rows.saturating_sub(over).max(1);
            head = self.lines(Which::Prompt);
        }
        // The heading of an open list, or what comes after the folder and the keys.
        let list = head.iter().position(|l| l.key == LIST);
        let after = || Some(head.iter().position(|l| l.key == CHOICE)? + 1);
        let board = list
            .or_else(after)
            .map_or_else(Vec::new, |at| head.split_off(at));
        let has_board = !board.iter().all(layout::is_blank);
        if std::mem::replace(&mut self.board, has_board) != has_board {
            // The board starts at its top, and what stands there without it does, too.
            self.scroll = Scroll::default();
            if has_board {
                self.side.start = None;
            }
        }
        let open = only
            .as_ref()
            .map(|(which, _)| *which)
            .or(self.tab.filter(|page| *page == self.focus))
            .filter(|_| !has_board);
        if open.is_some() || self.first_run() {
            head.retain(|l| !layout::is_blank(l));
            // In the lowest panes the list needs the row.
            if self.rows < FOOT[1] {
                head.retain(|l| l.key != HEAD);
            }
            if narrow || self.first_run() || open == Some(Which::Setup) {
                head.retain(|l| l.key != CHOICE);
            }
        }
        let width = usize::from(self.cx(Which::Prompt).width);
        // A provider's error can be any length.
        let most = (rows / 3).max(3);
        let mut words = Vec::new();
        let mut say = |key: &str, tone, text: &str| {
            let rows = few(text, width, most).into_iter();
            words.extend(rows.map(|(row, join)| Line {
                tap: (key == END_PASTE).then(|| crate::view::Tap(END_PASTE.into())),
                join,
                ..Line::new(key, vec![Piece::new(tone, row)])
            }));
            if key == queue::FINISHED
                && let Some(last) = words.last_mut()
            {
                last.asks = true;
            }
        };
        if let Some(notice) = &self.paste_notice {
            let words = if notice.stopped {
                "The paste stopped halfway. Esc ends it."
            } else if notice.discarded {
                "Home discarded the rest of the paste."
            } else {
                "The rest of the paste arrived."
            };
            say(END_PASTE, Tone::Text, words);
        } else if let Some(said) = &self.said {
            // An instruction that wraps can push Open browser off a short screen.
            // Choose the wording here so resizing also updates a visible hint.
            let text =
                if said.window.is_some() && rows < REQUEST + ASKED && said.words.len() > width {
                    if said.reply.is_some() {
                        "Finish signing in."
                    } else {
                        "Use the sign-in page."
                    }
                } else {
                    &said.words
                };
            say(said.key, Tone::Text, text);
        } else if self.update_until.is_some()
            && self.connected()
            && !self.is_busy()
            && !self.parts[Which::Prompt as usize].has_draft()
            && !has_board
            && !self.first_run()
            && let Some(prompt) = head.iter_mut().find(|line| line.key == "prompt")
        {
            // Replace only the hint in an empty prompt. Short panes put the
            // folder and keys in the footer and have no spare message row.
            let message = match &self.home.update {
                Update::Quiet => None,
                Update::Available { version, .. } => Some(format!("Vapor {version} available  ?")),
                Update::Installed { version } => Some(format!("Vapor {version} installed")),
            };
            if let Some(message) = message.filter(|m| m.len() + 2 <= width) {
                prompt.left = vec![Piece::new(Tone::Changed, message)];
            }
        }
        // Before the daemon ever ran, setup says what to do about it.
        let setup = !self.known && !self.lines(Which::Setup).is_empty();
        let away = self.away.as_ref().filter(|_| !setup);
        let away = away.filter(|away| away.say_at.is_none());
        if let Some(away) = away {
            let tone = if away.stuck { Tone::Low } else { Tone::Dim };
            say("offline", tone, &away.words);
        }
        let had = head.len();
        speak(&mut head, words);
        // Nobody asked for the daemon's words, so nothing below them moves. A second row takes
        // the empty one above.
        let empty = head.iter().rposition(layout::is_blank);
        if let Some(empty) = empty.filter(|_| away.is_some() && head.len() > had) {
            head.remove(empty);
        }

        let tall = self.tall;
        let own = heading(&head);
        // Without a heading, an empty row stands above the prompt. The part has a heading, too.
        let used = usize::from(own == 0) + head.len() + if tall { 4 } else { 1 };
        let room = rows.saturating_sub(used);
        self.room = u16::try_from(room).unwrap_or(1).max(1);
        let board = if has_board { board } else { Vec::new() };
        let all = |screen: &Self| ALL[1..].iter().map(|w| (*w, screen.lines(*w))).collect();
        let low = if only.is_none() && !self.first_run() {
            3
        } else {
            0
        };
        let parts = match only {
            None if self.first_run() => all(self),
            None if let Some(page) = self.tab => self.tab_parts(page),
            // A focused inline grid can hide the queue and usage to keep its
            // selection visible. The cached row counts cannot express that.
            None if self.in_grid(self.focus) && !self.has_tiles() => {
                self.share(rows, &head, &board)
            }
            None => match self.closed.filter(|_| self.open.is_some()) {
                Some(rooms) => {
                    self.rooms = rooms;
                    all(self)
                }
                None => {
                    let parts = self.share(rows, &head, &board);
                    self.closed = Some(self.rooms);
                    parts
                }
            },
            // These use the room there is: for pages of text, for space between rows, and for
            // the size of a graph.
            Some((which @ (Which::Queue | Which::Setup | Which::Usage), _)) => {
                vec![(which, self.lines(which))]
            }
            // Keep the list we measured, and the room that it heard of. A search can have
            // thousands of results.
            Some(list) => {
                self.rooms = self.closed.unwrap_or_default();
                vec![list]
            }
        };
        // Sticky headings belong to a list on its own. With a returned
        // answer above it, the headings scroll with their respective rows.
        let shared = self.tab == Some(self.focus)
            && parts
                .iter()
                .any(|(w, rows)| *w == Which::Queue && !rows.is_empty());
        Stack {
            head,
            board,
            parts,
            open: open.is_some() && !shared,
            tall,
            // The missions and the usage, with setup between them. They stay where they are
            // when a request or a session comes.
            low: if self.tab.is_some() && !self.overview() {
                0
            } else {
                low
            },
            space: None,
        }
    }

    /// The last rows: a line, and what the highlighted row spells out.
    fn foot(&mut self) {
        if self.foot_rows == 0 {
            return;
        }
        let which = self.focus;
        let selected = self.selection_foot();
        let deselects = self.esc_deselects();
        let Foot {
            mut left,
            mut right,
        } = match &self.help {
            _ if self.replies.open() => Foot {
                left: if self.columns.tiles.is_some() {
                    vec![Token::new(Tone::Dim, "Select another session").or(1, "Sessions")]
                } else {
                    vec![Token::new(Tone::Dim, "Sessions")]
                },
                right: vec![Token::new(
                    Tone::Text,
                    if deselects {
                        "Esc Deselect"
                    } else {
                        "Esc Back"
                    },
                )],
            },
            Some(help) if help.preview.is_some() => help::draft_foot(),
            Some(_) => help::foot(),
            // Enter first brings the highlighted choice and its terms into view.
            None if which == Which::Setup
                && self.open == Some(Which::Setup)
                && self.frame.target().is_none_or(|at| {
                    let row = &self.frame.rows[at];
                    row.is_unread() || (self.scroll.free && row.cut.hides())
                }) =>
            {
                Foot {
                    left: vec![Token::new(Tone::Dim, "Vapor defaults").or(10, "")],
                    right: crate::settings::enter("review choices", "review", &self.cx(which)),
                }
            }
            None if self.clipped_default(which) => Foot {
                left: vec![Token::new(Tone::Dim, "Esc cancel").tap(crate::defaults::CANCEL)],
                right: vec![Token::new(Tone::Caution, "Enlarge to review")],
            },
            None if which == Which::Usage && self.compact_usage() && !self.folded(which) => Foot {
                left: vec![Token::new(Tone::Dim, "Usage")],
                right: vec![Token::new(Tone::Dim, "Enter show usage")],
            },
            None if self.folded(which) => Foot {
                left: Vec::new(),
                right: vec![Token::new(Tone::Dim, "Enter expand")],
            },
            None => self.parts[which as usize].foot(&self.home, &self.cx(which)),
        };
        // The price and its key stay where Enter agrees to them.
        let pays = |tap| prompt::paid::shortcut(tap).is_some();
        let paid = left.iter().chain(&right).filter_map(Token::does).any(pays);
        if let Some(Foot {
            left: says,
            right: keys,
        }) = selected.filter(|_| !paid)
        {
            // Enter goes on with all of the text. What it does stays in the row as long as it
            // fits, and so does the folder, which a low or a narrow pane has nowhere else.
            let opens_folders = |token: &Token| token.does().is_some_and(prompt::opens_folders);
            let folder = left.into_iter().find(opens_folders);
            left = says;
            left.extend(folder.map(|token| token.until(60)));
            if !keys.is_empty() {
                let enter = right.into_iter().rfind(Token::is_enter);
                right = keys;
                right.extend(enter.map(|token| token.until(95)));
            }
        }
        if left.is_empty() || right.is_empty() {
            let about = self.about_highlight();
            if left.is_empty() {
                left = about.left;
            }
            if right.is_empty() {
                right = about.right;
            }
        }
        // These fill the preview by themselves. A pointer can bring something else there, and it
        // moves nothing.
        let preview = !(self.home.needs.is_empty() && self.home.sessions.is_empty());
        let margins = self.columns.foot(preview && !self.replies.open());
        let width = margins.across().len().saturating_sub(2) as u16;
        let mut line = Line {
            form: Form::Foot,
            key: "foot".into(),
            ..fit::line(left, right, width)
        };
        // Some parts name the key and some have its sign. In a tight row, it is the sign.
        for piece in &mut line.right {
            if let Piece::Text { text, .. } = piece
                && margins.width < KEY_NAMES
                && let Some(does) = text.strip_prefix("Enter ")
            {
                *text = format!("↵ {does}");
            }
        }
        // [screen.guard] The fixed head can lose its last rows in a short pane.
        // Keep the action and its quote together, including after a resize.
        if which == Which::Prompt
            && let Some(tap) = line.right.iter().find_map(|piece| match piece {
                Piece::Text { tap: Some(tap), .. } if prompt::paid::shortcut(tap).is_some() => {
                    Some(tap)
                }
                _ => None,
            })
        {
            if self.paste_stopped() {
                line.left = vec![Piece::tap(Tone::Dim, "Esc ends paste", END_PASTE)];
                line.right.clear();
            } else if self
                .frame
                .rows
                .iter()
                .any(|row| row.which == Which::Prompt && row.key == prompt::paid::LAST)
            {
                line.key = format!("{}{width}/{}", prompt::paid::ACTION, tap.0);
            } else {
                line.left = vec![Piece::new(Tone::Caution, "Enlarge the pane to review.")];
                line.right.clear();
            }
        }
        let last = self.rows - 1 - self.tab_rows();
        let hidden = self.count_hidden();
        // A very low pane has no line above it. That something needs the person comes first.
        if self.foot_rows == 1
            && let Some(count) = hidden
        {
            let form = Form::Foot;
            let count = (Which::Queue, Line { form, ..count });
            self.frame.foot(Region::Main, margins, last, count);
            return;
        }
        if self.foot_rows > 1 {
            let reserved = hidden.as_ref().map_or(0, |count| {
                count.right.iter().map(Piece::width).sum::<usize>() + 3
            });
            let room = margins.rule().len().saturating_sub(reserved) as u16;
            let detail =
                self.open.is_some() || self.board || self.help.is_some() || self.tab == Some(which);
            let controls = if detail {
                self.frame.pages.and_then(|pages| pages.controls(room))
            } else if self.known && self.connected() && !self.starting() {
                controls::home(
                    self.home.wake,
                    room,
                    !self.replies.open()
                        && !crate::picker::restricted(&self.home)
                        && !self.home.settings.rows.is_empty()
                        && self.home_control(controls::SETTINGS).is_none(),
                )
            } else {
                None
            };
            let mut rule = controls.unwrap_or_default();
            let which = if let Some(count) = hidden {
                rule.right = count.right;
                rule.tap = count.tap;
                if rule.key.is_empty() {
                    rule.key = HIDDEN_COUNT.into();
                }
                Which::Queue
            } else {
                Which::Prompt
            };
            let form = Form::Rule;
            let rule = (which, Line { form, ..rule });
            self.frame.foot(Region::Main, margins, last - 1, rule);
            // Its words end with the last row, and only the line goes on to the edge of the pane.
            if !self.replies.open()
                && let Some(row) = self.frame.rows.last_mut()
            {
                row.margins = Margins {
                    from: 0,
                    cols: self.cols,
                    width: self.cols.saturating_sub(margins.left + 1),
                    ..margins
                };
            }
        }
        self.frame.foot(Region::Main, margins, last, (which, line));
    }

    /// What a part leaves out there: the title of the highlighted item, and what Enter does.
    fn about_highlight(&self) -> Foot {
        let dim = |words: &str| vec![Token::title(Tone::Dim, words, 8)];
        if self.focus == Which::Prompt {
            let (left, right) = match self.first_run() {
                true => ("", "↵ setup"),
                false => ("⇥ models · ⇧⇥ effort", "↵ start"),
            };
            return Foot {
                left: dim(left),
                right: dim(right),
            };
        }
        let lines = self.lines(self.focus);
        let Some(marked) = lines.iter().find(|line| line.marked) else {
            return Foot::default();
        };
        let item = lines.iter().filter(|line| line.key == marked.key);
        let pieces = item.flat_map(|line| &line.left);
        let words = |is: fn(Tone) -> bool| {
            // The sign before a title says nothing by itself.
            let says = |text: &&str| text.contains(char::is_alphanumeric);
            pieces.clone().find_map(|piece| match piece {
                Piece::Text { text, tone, .. } if is(*tone) => Some(text.trim()).filter(says),
                _ => None,
            })
        };
        let pill = words(|tone| tone == Tone::On);
        let title = words(|tone| matches!(tone, Tone::Title | Tone::Name))
            .or_else(|| words(|tone| tone == Tone::Text))
            // A name in the gray of a group. Beside a chosen word, it would be another choice.
            .or_else(|| words(|_| true).filter(|_| pill.is_none()));
        let does = pill.unwrap_or("open");
        Foot {
            left: dim(title.unwrap_or_default()),
            right: dim(&format!("↵ {does}")),
        }
    }

    /// [missions.stop] When the queue is covered, count the requests for attention.
    /// Completed briefs have their own count when the last request leaves.
    fn queue_count(&self) -> Option<(Piece, String)> {
        let needs = &self.home.needs;
        let mut ready = needs.iter().filter(|n| !n.waiting_for_info());
        let first = ready.next()?;
        let count = 1 + ready.count();
        let requests = needs
            .iter()
            .filter(|n| !n.waiting_for_info() && !queue::completed(n))
            .count();
        if requests == 0 {
            let words = match count {
                1 => "1 result".into(),
                count => format!("{count} results"),
            };
            return Some((queue::sign(first), words));
        }
        let words = match requests {
            1 => "1 needs you".into(),
            count => format!("{count} need you"),
        };
        Some((Head::of(Which::Queue).sign, words))
    }

    /// An open list and the board can fill a small pane, also while something needs the person.
    /// The line above the last row says so, or the last row itself, with the sign of the
    /// heading that has no room.
    fn count_hidden(&self) -> Option<Line> {
        // The issue preview handles its own taps. Keep the only row for
        // opening or cancelling the draft, even when a request arrives.
        if matches!(&self.help, Some(help) if help.preview.is_some()) {
            return None;
        }
        let asks = |row: &Row| row.which == Which::Queue && !row.spots.is_empty();
        if self.frame.rows.iter().any(asks) {
            return None;
        }
        let (sign, words) = self.queue_count()?;
        // Sent answers can be hidden before the next update removes them.
        if !self.folded(Which::Queue)
            && self.lines(Which::Queue).iter().all(|line| line.key == HEAD)
        {
            return None;
        }
        let words = vec![sign, Piece::new(Tone::Text, format!(" {words}"))];
        Some(Line {
            tap: Some(crate::view::Tap(HIDDEN_COUNT.into())),
            ..Line::new(HIDDEN_COUNT, Vec::new()).right(words)
        })
    }

    /// The rows of all parts under the prompt, each in the fullest form that has room. Every
    /// list shows something in every pane, so each of them hears how many rows it may take
    /// under its heading.
    ///
    /// The headings and the queue come first. Of the rest, the missions and the usage get up to
    /// half, and the sessions all that these don't need. What a request or a longer prompt
    /// takes, only the sessions give, so nothing else moves when one comes.
    fn share(&mut self, rows: usize, head: &[Line], board: &[Line]) -> Vec<(Which, Vec<Line>)> {
        let narrow = self.cx(Which::Prompt).narrow();
        let (tall, high) = (self.tall, self.rows >= HIGH && !narrow);
        if high {
            self.rooms[Which::Queue as usize] = u16::try_from(rows / 5).ok();
        }
        let trimmed = |which: &Which| (*which, layout::trim(self.lines(*which)));
        let mut parts: Vec<_> = ALL[1..].iter().map(trimmed).collect();

        // What the headings, the short forms, and the usual prompt leave, and how much of that
        // the queue and a longer prompt leave. Empty rows give way, but on a phone a thumb
        // needs them.
        let usual = heading(head).max(1) + if tall { 2 } else { 1 };
        let free = |blank: bool| {
            let count = |lines: &[Line]| match blank {
                true => lines.len(),
                false => lines.iter().filter(|line| !layout::is_blank(line)).count(),
            };
            let size = |lines: &Vec<Line>| match lines.len() {
                0 => 0,
                _ => count(lines) + layout::gap(lines, tall) * usize::from(blank),
            };
            let above = usize::from(blank && heading(head) == 0);
            // The empty row after the board stays, so that the next part doesn't read as more
            // of it.
            let after = usize::from(tall && !blank && count(board) > 0);
            let prompt = above + count(head) + count(board) + after;
            let lists: usize = parts[1..].iter().map(|(_, lines)| size(lines)).sum();
            let all = rows.saturating_sub(lists);
            let left = all.saturating_sub(prompt + size(&parts[0].1));
            (all.saturating_sub(prompt.min(usual)), left)
        };
        // Inline grids get the gap left after the stack is placed. Count its
        // blank rows too. The stack only removes them when it overflows.
        if self.in_grid(Which::Sessions) && !self.has_tiles() {
            if self.in_grid(self.focus) && free(true).1 < 4 {
                for (which, lines) in &mut parts {
                    if matches!(which, Which::Queue | Which::Usage) {
                        lines.clear();
                    }
                }
            }
            return parts;
        }
        let (all, mut spare) = free(tall || narrow);
        if tall && !narrow {
            // The first few sessions, and two rows of the others, matter more than the empty
            // rows between the lists.
            spare = spare.max(free(false).1.min(SOME + 2));
        }
        let queue = parts[0].1.len();
        let apart = self.has_tiles() || self.folded(Which::Sessions);
        let keeps = if apart { 0 } else { SOME };

        let half = (all / 2).min(spare.saturating_sub(keeps));
        let mut give = |which: Which, most: usize| {
            let lines = &mut parts[which as usize - 1].1;
            if lines.is_empty() || most == 0 {
                return 0;
            }
            let had = lines.len();
            let room = had - heading(lines) + most;
            self.rooms[which as usize] = u16::try_from(room).ok();
            *lines = layout::trim(self.lines(which));
            lines.len().saturating_sub(had)
        };
        let missions = give(Which::Missions, half.div_ceil(3).max(2).min(half));
        let usage = give(Which::Usage, half.saturating_sub(missions));
        spare = spare.saturating_sub(missions + usage);
        spare = spare.saturating_sub(give(Which::Sessions, spare));
        // What the sessions don't need goes back to the others.
        if high {
            spare = spare.saturating_sub(REQUEST.saturating_sub(queue));
        }
        for (which, part) in [
            (Which::Missions, 3),
            (Which::Usage, 1),
            (Which::Missions, 1),
        ] {
            spare = spare.saturating_sub(give(which, spare / part));
        }
        if high {
            // These rows are empty, so nothing moves when more requests stand on them.
            give(Which::Queue, spare);
        }
        parts
    }

    fn inspected(&self) -> Option<Item> {
        let key = self.parts[self.focus as usize].inspected()?;
        Some((self.focus, key.to_owned()))
    }

    /// A request, a pointed item, or the highlight takes priority over session updates.
    fn beside(&mut self) {
        let Some(margins) = self
            .columns
            .side
            .or_else(|| self.mission_detail().then_some(self.columns.main))
        else {
            self.side.shown = None;
            self.shade();
            return;
        };
        // Keep the previous preview until the new session has something to show.
        if let Some(id) = self
            .side
            .start
            .take_if(|id| self.home.session(id).is_some())
        {
            self.side.kept = Some((Which::Sessions, id));
            self.side.feed.keep(self.ms);
        }
        let preview = [self.inspected(), self.side.pointed.clone()]
            .into_iter()
            .flatten()
            .find_map(|item| self.more(item));
        if preview.is_none() && self.draw_feed(margins) {
            return;
        }
        let first = self.home.needs.iter().find(|n| !n.waiting_for_info());
        let newest = self
            .home
            .sessions
            .iter()
            .max_by_key(|session| session.updated);
        let items = [
            self.highlighted(),
            self.side.kept.clone(),
            first.map(request),
            newest.map(|session| (Which::Sessions, session.id.clone())),
        ];
        let found =
            preview.or_else(|| items.into_iter().flatten().find_map(|item| self.more(item)));
        let (item, lines) = found.unzip();
        let detail = self.mission_detail();
        if item != self.side.shown || detail != self.side.detail {
            self.side.scroll = Scroll::default();
        }
        self.side.detail = detail;
        self.side.shown = item;
        if let Some(item) = self.side.shown.as_ref().filter(|i| i.0 != Which::Prompt) {
            self.side.kept = Some(item.clone());
        }
        self.shade();
        // Enter does something else than usual for a moment, so a row says what.
        let hidden = self.hidden_request();
        let high = self.high();
        let rows = high - hidden.as_ref().map_or(0, |_| high.min(2));
        let which = self
            .side
            .shown
            .as_ref()
            .map_or(Which::Prompt, |item| item.0);
        let (lines, scroll) = (lines.unwrap_or_default(), &mut self.side.scroll);
        // All headings begin in the first row. Without one, that row stays empty.
        let top = u16::from(lines.first().is_none_or(|line| line.form != Form::Rule));
        let rows = top..rows.saturating_sub(1);
        self.frame.beside(margins, rows, which, lines, scroll);
        if let Some(title) = hidden {
            let words = Piece::new(Tone::Dim, format!("Enter: show {title}"));
            let line = (Which::Prompt, Line::new("", vec![words]));
            let last = high.saturating_sub(2);
            self.frame.foot(Region::Side, margins, last, line);
        }
    }

    /// Marks what is under the pointer, and what the preview is about: a request, and also the
    /// session that asks.
    fn shade(&mut self) {
        let under = self.pointer.and_then(|at| self.item_at(at));
        let items = [under, self.side.shown.clone()].into_iter().flatten();
        let items = items.map(|item| (self.need(item.0, &item.1).cloned(), item));
        let items: Vec<_> = items.collect();
        for row in &mut self.frame.rows {
            let about = |(need, (which, key)): &(Option<Need>, Item)| match (need, row.which) {
                (Some(need), Which::Queue) => is_about(&row.key, need),
                (Some(need), Which::Sessions) => need.session.as_ref() == Some(&row.key),
                _ => row.which == *which && row.key == *key,
            };
            row.shown = row.which != Which::Prompt && items.iter().any(about);
        }
    }

    /// The item at this cell, if a tap can do something with it. The prompt is one big field.
    fn item_at(&self, (col, row): (u16, u16)) -> Option<Item> {
        let row = &self.frame.rows[self.frame.at(col, row)?];
        let of_a_list = row.form == Form::Row && row.which != Which::Prompt;
        if !of_a_list
            || (row.region == Region::Side && !self.side.feed.showing())
            || row.key.is_empty()
        {
            return None;
        }
        let taps = |other: &Row| other.tap.is_some() || other.spots.iter().any(|s| s.tap.is_some());
        let mut all = self
            .frame
            .rows
            .iter()
            .filter(|other| other.item() == row.item());
        all.any(taps).then(|| (row.which, row.key.clone()))
    }

    fn highlighted(&self) -> Option<Item> {
        let row = &self.frame.rows[self.frame.target()?];
        Some((row.which, row.key.clone()))
    }

    /// The request that this item of the queue is about.
    fn need(&self, which: Which, key: &str) -> Option<&Need> {
        let mut needs = self.home.needs.iter();
        needs.find(|need| which == Which::Queue && is_about(key, need))
    }

    /// The title of the highlighted request, while the pointer has brought something else into
    /// the preview. Someone who reads that must not answer the request with Enter.
    fn hidden_request(&self) -> Option<String> {
        let shown = self.side.shown.as_ref();
        let shown = shown.filter(|_| self.side.pointed.is_some())?;
        let item = self.highlighted().filter(|item| item != shown)?;
        let (which, key) = (item.0, item.1.as_str());
        let mut rows = self.frame.rows.iter();
        rows.find(|row| row.asks && row.item() == (Region::Main, which, key))?;
        let need = self.need(which, key);
        if need.is_some_and(|need| shown.0 == which && is_about(&shown.1, need)) {
            return None;
        }
        Some(need.map_or_else(|| "the request".into(), |need| need.from.clone()))
    }

    /// More about this item. Not every item has more. A session that asks for something stands
    /// for its request.
    fn more(&self, item: Item) -> Option<(Item, Vec<Line>)> {
        let mut needs = self.home.needs.iter();
        let asks =
            needs.find(|need| need.session.as_ref() == Some(&item.1) && !need.waiting_for_info());
        let asks = asks.filter(|_| item.0 == Which::Sessions);
        let asks = asks.map(request);
        let all = [asks, Some(item)].into_iter().flatten();
        let mut all = all.map(|item| (self.preview(&item), item));
        let (lines, item) = all.find(|(lines, _)| !lines.is_empty())?;
        Some((item, lines))
    }

    fn preview(&self, (which, key): &Item) -> Vec<Line> {
        let cx = self.cx(*which);
        let detail = *which == Which::Missions && self.mission_detail();
        let beside = cx
            .beside
            .or_else(|| detail.then_some((self.columns.main.width, self.high())));
        let Some((width, rows)) = beside.filter(|_| self.known && !key.is_empty()) else {
            return Vec::new();
        };
        let cx = Cx {
            width,
            rows,
            room: None,
            focused: detail,
            ..cx
        };
        let part = &self.parts[*which as usize];
        let lines = part.preview(key, &self.home, &cx);
        let head = part.preview_head(key, &self.home, &cx);
        let Some(head) = head.filter(|_| !lines.is_empty()) else {
            return lines;
        };
        let head = head.rows(width, self.tall, detail).into_iter();
        let head = head.map(|line| Line {
            key: key.clone(),
            ..line
        });
        head.chain(lines).collect()
    }

    // ---- What the daemon sends only when it is asked ----

    /// Notes what the new frame needs from the daemon.
    fn want(&mut self) {
        if !self.known {
            return;
        }
        for which in ALL {
            let cx = self.cx(which);
            if let Some(request) = self.parts[which as usize].wants(&self.home, &cx) {
                self.ask(which, request);
            }
        }
        let start = self.tiles.scroll.offset;
        let end = start + self.tiles.body.len();
        let places = self.tiles.wall.places.iter();
        let (tall, low): (Vec<_>, Vec<_>) = places
            .filter(|p| p.top < end && p.top + p.rows > start)
            .partition(|p| p.is_tall());
        let mut sessions: Vec<_> = tall.iter().map(|p| p.key.clone()).collect();
        sessions.extend(self.side.feed.visible().cloned());
        if !self.replies.open()
            && let Some((which, key)) = &self.side.shown
        {
            sessions.extend(self.parts[*which as usize].looks_at(key, &self.home));
        }
        let rows = self.frame.rows.iter();
        let rows = rows.filter(|row| row.which == Which::Sessions && row.region == Region::Main);
        // A low tile has only the row about what goes on, as in the list.
        let rows = rows.map(|row| &row.key).chain(low.iter().map(|p| &p.key));
        let mut rows: Vec<_> = rows.cloned().collect();
        rows.sort_unstable();
        rows.dedup();
        let inline = !self.in_grid(Which::Sessions);
        let part = &self.parts[Which::Sessions as usize];
        rows.retain(|id| {
            let live = self.home.session(id);
            let session = live.or_else(|| part.closed_session(id));
            if (inline && live.is_some() && part.expanded(id))
                || session.is_some_and(crate::tiles::needs_excerpt)
            {
                sessions.push(id.clone());
                return false;
            }
            live.is_some() && !sessions.contains(id)
        });
        sessions.sort_unstable();
        sessions.dedup();
        let detail = self.reading_session();
        if let Some(id) = detail {
            // The selected session goes first. Other visible tiles keep their previews.
            sessions.retain(|key| key != id);
            rows.retain(|key| key != id);
            if self.home.session(id).is_some() {
                sessions.insert(0, id.to_owned());
            }
        }
        self.watch(InView {
            drafts: self.replies.protected_sessions(),
            sessions,
            rows,
            detail: detail.is_some_and(|id| self.home.session(id).is_some()),
        });
    }

    fn watch_reader(&mut self, session: Option<String>) {
        self.watch(InView {
            drafts: self.replies.protected_sessions(),
            detail: session.is_some(),
            sessions: session.into_iter().collect(),
            rows: Vec::new(),
        });
    }

    fn watch(&mut self, wanted: InView) {
        let same = match &self.look.sent {
            Some(sent) => *sent == wanted,
            // An earlier daemon doesn't know the request, so nobody sends it without a reason.
            None => wanted.is_empty() && !self.look.reset,
        };
        if same {
            self.look.due = None;
        } else if self.look.wanted != wanted || self.look.due.is_none() {
            self.look.due = Some(self.ms + if self.look.sent.is_some() { LOOK } else { 0 });
        }
        // [screen.fast] [sessions.open] A second reader can ask to archive during
        // the hover delay. Report a selection or a draft starting or clearing at once.
        let immediate = wanted.detail
            && self.look.sent.as_ref().is_none_or(|sent| {
                wanted.selected() != sent.selected() || wanted.drafts != sent.drafts
            });
        self.look.wanted = wanted;
        if immediate {
            self.look.due = Some(self.ms);
        }
    }

    /// Asks for the words of the sessions in view.
    fn send_look(&mut self) {
        if self.look.due.take_if(|due| self.ms >= *due).is_none() {
            return;
        }
        let look = self.look.wanted.clone();
        // Back can be undone before this request leaves. Until it does,
        // the daemon need not send the full answer a second time.
        if let Some(id) = self.look.sent.as_ref().and_then(InView::selected)
            && look.selected() != Some(id)
            && let Some(recent) = self.home.recent.iter_mut().find(|r| r.session == id)
        {
            recent.keep_preview();
        }
        self.look.sent = Some(look.clone());
        self.look.reset = false;
        let InView {
            drafts,
            sessions,
            rows,
            detail,
        } = look;
        // What goes on is soon out of date. A row that comes back into view asks again.
        let seen = |id: &String| sessions.contains(id) || rows.contains(id);
        let shown = &self.frame.rows;
        let grid = !self.tiles.wall.places.is_empty();
        self.home.live.retain(|now| {
            let stays = seen(&now.id);
            // Losing an update offscreen can shorten a wrapped card and
            // move the scrollbar. A closed session can still be in view.
            self.stale |= !stays && (grid || shown.iter().any(|row| row.key == now.id));
            stays
        });
        // The words come with the feed, so nobody waits for this reply.
        self.asked_so_far += 1;
        let look = HomeRequest::Look {
            drafts,
            sessions,
            rows,
            detail,
        };
        self.effects.push(Effect::Ask(self.asked_so_far, look));
    }

    // ---- What the person does ----

    /// For a host that shows each change immediately.
    pub fn input(&mut self, input: Input, ms: u64) {
        self.catch_up();
        self.shown(ms);
        self.input_at(input, ms, ms);
        self.shown(ms);
    }

    /// Only the guard uses the arrival time. Timers keep running while input waits.
    pub(crate) fn input_at(&mut self, input: Input, ms: u64, arrived: u64) {
        self.input_with(input, ms, arrived, &mut Vec::new().drain(..).peekable());
    }

    fn take(&mut self, input: Input, ms: u64, arrived: u64, more: &mut More) {
        self.ms = ms;
        if matches!(
            input,
            Input::Key(_) | Input::Paste(_) | Input::PasteStopped(_) | Input::Tap { .. }
        ) {
            self.last_key = arrived;
        }
        self.idle.input(&input);
        if matches!(
            input,
            Input::Focus(false) | Input::Key(_) | Input::Tap { .. } | Input::Paste(_)
        ) {
            self.reveal.cancel();
        }
        if (self.links.is_some() || self.replies.open())
            && self.words_due.is_some()
            && matches!(
                input,
                Input::Tap { .. }
                    | Input::Key(Key {
                        code: Code::Enter,
                        ..
                    })
            )
        {
            // Live counts enter Home before their paced repaint. Compare the
            // pending value first so a changed review must be shown again.
            (self.by_daemon, self.stale) = (true, true);
        }
        // Keys that arrive together each act on what the one before them did.
        self.catch_up();
        self.stale = !matches!(input, Input::Point { .. } | Input::Focus(_));
        // Hover, scroll, and terminal capability reports can reach
        // an inactive window. Only a gesture or focus report returns.
        if matches!(
            input,
            Input::Focus(_)
                | Input::Key(_)
                | Input::Tap { .. }
                | Input::Press { .. }
                | Input::Paste(_)
                | Input::PasteStopped(_)
        ) {
            self.elsewhere = matches!(input, Input::Focus(false));
        }
        if self.elsewhere {
            self.activity = activity::Activity::default();
        }
        if !self.elsewhere {
            self.words_due = self.words_due.map(|_| self.words_at + WORDS);
        }
        // [screen.guard] The comparison covers the prompt and every list. A
        // wheel, a missed tap, or a search shortcut must not act behind it.
        if self.comparing() {
            match input {
                Input::Point { .. } | Input::Wheel { .. } => return,
                Input::Key(key) if key.ctrl || key.alt => return,
                Input::Tap { col, row } if !self.is_as_seen((col, row), arrived) => return,
                _ => {}
            }
        }
        if matches!(input, Input::Paste(_) | Input::PasteStopped(_))
            && let Some(target) = self.buffered_paste.take()
            && self.parts[self.focus as usize].private_paste_target() != Some(&target)
        {
            // A timeout can leave more words arriving as individual keys.
            self.paste_notice = Some(PasteNotice {
                stopped: matches!(input, Input::PasteStopped(_)),
                private: Some(target),
                discarded: true,
                rows: Vec::new(),
            });
            return;
        }
        if self.link_input(&input, arrived) {
            return;
        }
        self.after_letters(&input, arrived);
        if self.inbox_input(&input, arrived) {
            return;
        }
        if !self.replies.open() && self.on_help(&input, arrived) {
            return;
        }
        if input == Input::Key(Key::plain(Code::Esc)) && self.paste_notice.take().is_some() {
            return;
        }
        if self.paste_stopped() {
            if input == Input::Key(prompt::paid::RESOLVE) {
                return;
            }
            // A slow connection can bring the rest a page at a time. Insert each
            // piece together so we don't lay out the screen for every letter.
            if let Some(first) = pasted_letter(&input) {
                let mut text = String::from(first);
                while let Some(letter) = more.peek().and_then(pasted_letter) {
                    text.push(letter);
                    more.next();
                }
                self.paste(&text);
                return;
            }
        }
        if self.selection_key(&input) || self.replies.open() && self.detail_input(&input, arrived) {
            return;
        }
        match input {
            Input::Key(key) => {
                self.paste_notice.take_if(|n| !n.stopped);
                self.key(key, arrived);
            }
            Input::PasteStopped(text) => {
                if !self.paste_stopped() {
                    self.paste_notice = Some(PasteNotice {
                        stopped: true,
                        private: self.parts[self.focus as usize]
                            .private_paste_target()
                            .cloned(),
                        discarded: false,
                        rows: Vec::new(),
                    });
                }
                self.paste(&text);
            }
            Input::Paste(_) | Input::PasteEnd => {
                if let Input::Paste(text) = input {
                    self.paste(&text);
                }
                if let Some(notice) = &mut self.paste_notice {
                    notice.stopped = false;
                }
            }
            Input::Tap { col, row } => self.tap(col, row, arrived),
            Input::Point { col, row } => self.point(col, row),
            Input::Wheel { by, col, row } => {
                self.still_until = ms + HOLD;
                let region = self.columns.region(col);
                if region == Region::Main
                    && let Some(at) = self.frame.at(col, row)
                    && self.frame.rows[at].review.is_some()
                {
                    let cx = self.cx(Which::Queue);
                    let key = &self.frame.rows[at].key;
                    if self.parts[Which::Queue as usize].scroll_request(
                        key,
                        ScrollBy::Lines(by),
                        &self.home,
                        &cx,
                    ) {
                        self.hush();
                        return;
                    }
                }
                if region == Region::Side && self.side.feed.showing() {
                    self.side.feed.scroll(by.into());
                    return;
                }
                let over_grids = region == Region::Tiles || !self.has_tiles();
                let scroll = if self.mission_detail() && !self.has_tiles() || region == Region::Side
                {
                    &mut self.side.scroll
                } else if over_grids && self.missions.area.contains(&row) {
                    &mut self.missions.scroll
                } else if over_grids && self.tiles.area.contains(&row) {
                    &mut self.tiles.scroll
                } else if region == Region::Tiles {
                    // [screen.rows] A blank column has no scroll position.
                    // A later feed must start with its first card in view.
                    return;
                } else {
                    &mut self.scroll
                };
                (scroll.free, scroll.tapped) = (true, None);
                scroll.offset = scroll.offset.saturating_add_signed(isize::from(by));
            }
            // What the terminal says about itself is for the painter.
            Input::Ink(_) | Input::Paper(_) | Input::NewColors | Input::Pictures => {}
            Input::Press { .. } | Input::Drag { .. } | Input::Release { .. } => {}
            // It changes the pace. The pointer may have left too, and no terminal says so.
            Input::Focus(here) => {
                self.stale |= !here && self.pointer.take().is_some();
                if !here {
                    self.release_hover();
                }
                if !here && self.close_voice() {
                    let words = "Voice stopped when you left this pane. Press F2 to go on.";
                    self.say(words.into(), None);
                    self.stale = true;
                }
                for which in [
                    Which::Prompt,
                    Which::Queue,
                    Which::Sessions,
                    Which::Missions,
                    Which::Setup,
                    Which::Usage,
                ] {
                    let cx = self.cx(which);
                    self.parts[which as usize].focus(here, &self.home, &cx);
                }
            }
        }
    }

    const fn scroll_of(&mut self, region: Region, which: Which) -> &mut Scroll {
        match region {
            Region::Main => &mut self.scroll,
            Region::Side => &mut self.side.scroll,
            Region::Tiles if matches!(which, Which::Missions) => &mut self.missions.scroll,
            Region::Tiles => &mut self.tiles.scroll,
        }
    }

    /// The pointer came to this cell. A light shade and the preview follow it. The highlight and
    /// the text cursor stay where they are, because Enter can approve a command.
    fn point(&mut self, col: u16, row: u16) {
        let was_over_feed = self.over_feed();
        let before = self.pointer.replace((col, row));
        let before = before.and_then(|at| self.item_at(at));
        let after = self.item_at((col, row));
        self.stale |= self.side.feed.showing() && was_over_feed != self.over_feed();
        if after.is_none() {
            self.release_hover();
        }
        // What the preview shows has the shade anyway.
        let apart = |item: &Option<Item>| item.is_some() && *item != self.side.shown;
        self.stale |= after != before && (apart(&before) || apart(&after));
        let Some(at) = self.frame.at(col, row) else {
            return;
        };
        let row = &self.frame.rows[at];
        let item = (row.which, row.key.clone());
        if row.region == Region::Tiles {
            // A session that starts or closes moves the others, so it waits until the pointer
            // has come to rest.
            self.still_until = self.ms + HOLD;
        }
        let new = row.region != Region::Side && self.side.pointed.as_ref() != Some(&item);
        // On the way from one item to the next, the preview stays.
        if new && self.more(item.clone()).is_some() {
            self.side.start = None;
            self.side.pointed = Some(item);
            self.stale = true;
        }
    }

    fn pressed_again(&self, arrived: u64) -> bool {
        self.pressed.is_some_and(|at| arrived < at + HOLD)
    }

    /// Find the visible target, including Settings when it fits beside Add a login.
    fn home_control(&self, action: &str) -> Option<(u16, u16)> {
        self.frame
            .rows
            .iter()
            .filter(|row| row.form == Form::Rule || row.which == Which::Usage)
            .find_map(|row| {
                let spot = row
                    .spots
                    .iter()
                    .find(|s| s.tap.as_ref().is_some_and(|tap| tap.0 == action))?;
                Some((spot.x, row.y))
            })
    }

    fn key(&mut self, key: Key, arrived: u64) {
        if key == Key::plain(Code::F4) || key.code == Code::F12 && !key.alt && !key.ctrl {
            let action = if key.code == Code::F4 {
                controls::SETTINGS
            } else if key.shift {
                controls::UNLOCKED
            } else {
                controls::AWAKE
            };
            // Use the same visible control, target, and guard as a tap.
            if let Some((col, row)) = self.home_control(action) {
                self.tap(col, row, arrived);
            }
            return;
        }
        let plain = key == Key::plain(key.code);
        let hidden = self.hidden_request().is_some();
        let pointed = self.side.pointed.take();
        if let Some((Which::Sessions, id)) = &self.side.shown
            && self.home.session(id).is_some()
            && (pointed.is_some() || self.focus == Which::Sessions)
        {
            self.side.feed.keep(self.ms);
        }
        self.pointer = None;
        // These parts also press the button on Shift+Enter. In a field it types a newline.
        let accepts_shift = matches!(self.focus, Which::Setup | Which::Missions | Which::Usage);
        let enter =
            key.code == Code::Enter && !key.ctrl && !key.alt && (!key.shift || accepts_shift);
        // A Space on a switch can also agree to send text. Require its notice in view.
        let space = self.focus == Which::Usage
            && key.code == Code::Char(' ')
            && self
                .frame
                .target()
                .is_none_or(|at| self.frame.rows[at].is_settings_offer());
        // A held Ctrl+R must not count a charge when the next record appears.
        let resolve = self.focus == Which::Prompt && key == prompt::paid::RESOLVE;
        let again = self.pressed_again(arrived);
        self.pressed = (enter || resolve).then_some(arrived);
        self.still_until = self.ms + HOLD;
        self.touched = true;
        let free = [
            &mut self.scroll,
            &mut self.tiles.scroll,
            &mut self.missions.scroll,
        ]
        .map(Scroll::follow);
        let save = self.focus == Which::Prompt
            && key.ctrl
            && key.code == Code::Char('s')
            && crate::picker::has_connections(&self.home);
        if (enter || space || save || resolve)
            && (again || hidden || !self.can_enter(free != [false; 3], arrived))
        {
            return;
        }
        self.hush();
        let quitting = std::mem::take(&mut self.quitting);
        let ctrl = |c| key.ctrl && !key.alt && key.code == Code::Char(c);
        let which = if ctrl('c') {
            let speaks =
                self.focus == Which::Prompt && self.parts[Which::Prompt as usize].is_busy();
            if !speaks && self.parts[Which::Queue as usize].interrupt(key) {
                if self.focus != Which::Queue {
                    self.say(
                        "Your answer stays where it is. Vapor didn't send it.".into(),
                        None,
                    );
                }
                return;
            }
            Which::Prompt
        } else if ctrl('f') {
            self.set_fold(Which::Sessions, false);
            Which::Sessions
        } else {
            self.focus
        };
        if plain && (free[0] || targets::leaves_last_page(&self.frame, which, key.code)) {
            let cx = self.cx(which);
            if self.targets.resume_page(
                &self.frame,
                which,
                key.code,
                self.parts[which as usize].as_mut(),
                &cx,
            ) {
                return;
            }
        }
        if ctrl('l') && self.can_fold(which) {
            self.set_fold(which, !self.folded(which));
            return;
        }
        // Once a search has words, Home and End go to the ends of those.
        let field = self.parts[which as usize].field();
        let edits = field.is_some_and(|field| !field.is_empty())
            && matches!(key.code, Code::Home | Code::End);
        if plain
            && !edits
            && self.in_grid(which)
            && !self.folded(which)
            && !self.mission_detail()
            && self.walk(which, key.code)
        {
            return;
        }
        let letter = key.letter();
        if letter == Some('?') && self.parts[which as usize].awaits_text() {
            return self.show_help(key, arrived);
        }
        match self.offer(which, key, arrived) {
            Did::Pass => {}
            Did::Letter(then) => return self.letter_acted(Some(which), key, then, arrived),
            did => {
                self.move_to(which);
                self.done(which, did);
                return;
            }
        }
        match key.code {
            _ if ctrl('c') && quitting => self.effects.push(Effect::End(Exit::Quit)),
            _ if ctrl('c') => {
                self.quitting = true;
                self.say("Press Ctrl+C again to quit.".into(), None);
            }
            Code::Up | Code::Down if plain => self.step(key.code == Code::Down),
            Code::Right if plain && self.has_tiles() => {
                if let Some(which) = [Which::Sessions, Which::Missions]
                    .into_iter()
                    .find(|w| self.shows(*w))
                {
                    self.move_to(which);
                }
            }
            // No part has a use for these, so they turn the pages of the preview.
            Code::PageUp | Code::PageDown
                if plain && (self.columns.side.is_some() || self.mission_detail()) =>
            {
                self.side.pointed = pointed;
                if self.side.feed.showing() {
                    self.side.feed.turn(key.code == Code::PageDown);
                    return;
                }
                let page = self.high().saturating_sub(4).max(1).cast_signed();
                let by = if key.code == Code::PageUp {
                    -page
                } else {
                    page
                };
                self.side.scroll.free = true;
                let offset = &mut self.side.scroll.offset;
                *offset = offset.saturating_add_signed(by.into());
            }
            Code::Esc if self.focus != Which::Prompt => self.move_to(Which::Prompt),
            // The prompt has nothing to close, but a list under it or beside it does.
            Code::Esc => {
                let search =
                    self.in_grid(Which::Sessions) && self.parts[Which::Sessions as usize].open();
                let search = search.then_some(Which::Sessions);
                if let Some(open) = self.open_part().or(search) {
                    let did = self.offer(open, key, arrived);
                    self.done(open, did);
                }
            }
            Code::Char(_) | Code::Tab | Code::Backspace | Code::Delete | Code::F2
                if self.focus != Which::Prompt && which == self.focus =>
            {
                let to = match letter {
                    // Among the rows, these two aren't the start of a text.
                    Some('?') => return self.show_help(key, arrived),
                    Some('/') if self.shows(Which::Sessions) => {
                        self.set_fold(Which::Sessions, false);
                        Which::Sessions
                    }
                    _ => Which::Prompt,
                };
                self.move_to(to);
                let did = self.offer(to, key, arrived);
                self.done(to, did);
            }
            _ => {}
        }
    }

    /// The prompt's fixed rows can lose the end of a long payer label.
    /// In Settings, a scroll can instead hide the beginning of the offer.
    fn clipped_default(&self, which: Which) -> bool {
        let mut review = self
            .frame
            .rows
            .iter()
            .filter(|row| row.which == which && row.key.starts_with(crate::defaults::REVIEW));
        review.next().is_some_and(|first| {
            first.cut.missing
                || !review.any(|row| {
                    row.spots.iter().any(|spot| {
                        spot.tap
                            .as_ref()
                            .is_some_and(|tap| tap.0 == crate::defaults::ACCEPT)
                    })
                })
        })
    }

    fn prompt_unread(&self, at: u64) -> bool {
        self.came_back.is_some_and(|since| !since.held(at))
    }

    /// A prompt that came back and the connection with the highlight have been in view for a
    /// moment.
    fn prompt_steady(&self, arrived: u64) -> bool {
        !self.prompt_unread(arrived)
            && self.frame.target().is_none_or(|at| {
                let row = &self.frame.rows[at];
                row.which != Which::Prompt
                    || !row.key.starts_with("connection/")
                    || self.targets.steady(arrived)
            })
    }

    /// The item with the highlight is in view and hasn't come or changed by itself a moment
    /// ago. The wheel may have left a part of it behind an edge.
    fn can_enter(&self, scrolled: bool, arrived: u64) -> bool {
        if self.clipped_default(self.focus) || self.unread.is_some_and(|since| !since.held(arrived))
        {
            return false;
        }
        if self.focus == Which::Prompt {
            return self.prompt_steady(arrived)
                && self.prompt_returned.is_none_or(|since| since.held(arrived));
        }
        let Some(at) = self.frame.target() else {
            return false;
        };
        let row = &self.frame.rows[at];
        // The search field can stay in view without its result, and the button of setup
        // without the price above it.
        if self.focus == Which::Sessions && row.cursor.is_some() || row.is_unread() {
            return false;
        }
        if self.in_grid(self.focus) && !self.mission_detail() {
            let key = self
                .grid(self.focus)
                .at
                .as_ref()
                .map_or(HEAD, |at| at.0.as_str());
            if row.item() != (Region::Tiles, self.focus, key) || !self.targets.settled(at, arrived)
            {
                return false;
            }
        }
        !(scrolled && row.cut.hides()) && self.targets.steady(arrived)
    }

    fn offer(&mut self, which: Which, key: Key, arrived: u64) -> Did {
        if !(self.known || matches!(which, Which::Prompt | Which::Setup | Which::Queue)) {
            return Did::Pass;
        }
        if self.folded(which) {
            if matches!(key.code, Code::Enter | Code::Right) {
                self.set_fold(which, false);
                return Did::Done;
            }
            return Did::Pass;
        }
        if which == Which::Usage && self.compact_usage() {
            if matches!(key.code, Code::Enter | Code::Right) && !key.ctrl && !key.alt {
                let cx = self.cx(which);
                let tap = crate::view::Tap(usage::COMPACT.into());
                return self.parts[which as usize].tap(&tap, &self.home, &cx);
            }
            return Did::Pass;
        }
        if which == Which::Queue && key == Key::plain(Code::Esc) && self.warn_before_close(arrived)
        {
            return Did::Done;
        }
        let mut cx = self.cx(which);
        // Only the paid action on the frame the terminal took can authorize
        // a start or resolve a charge. Keys can arrive before a repaint.
        if which == Which::Prompt
            && (key == Key::plain(Code::Enter) || key == prompt::paid::RESOLVE)
            && let Some((at, row)) =
                self.frame.rows.iter().enumerate().find(|(_, row)| {
                    row.which == which && row.key.starts_with(prompt::paid::ACTION)
                })
            && let Some(tap) = row
                .spots
                .iter()
                .filter_map(|s| s.tap.as_ref())
                .find(|tap| prompt::paid::shortcut(tap) == Some(key))
        {
            if !self.targets.settled(at, arrived) {
                return Did::Done;
            }
            return self.parts[which as usize].tap(tap, &self.home, &cx);
        }
        if which == Which::Missions
            && self.mission_detail()
            && matches!(key.code, Code::Up | Code::Down | Code::Left | Code::Right)
        {
            // The actions wrap at the width of the reader, which can span several cards.
            cx.width = self.columns.conversation().width;
            self.side.scroll.follow();
        }
        self.parts[which as usize].key(key, &self.home, &cx)
    }

    /// Esc drops the words. If the notice is out of view, repeat it
    /// under the prompt before letting Esc close the field.
    fn warn_before_close(&mut self, arrived: u64) -> bool {
        let mut seen = self.targets.in_view(arrived);
        if seen.any(|(_, key, _)| key == queue::FINISHED) {
            return false;
        }
        let lines = self.lines(Which::Queue);
        if !lines.iter().any(|row| row.key == queue::FINISHED) {
            return false;
        }
        let mut rows = self
            .frame
            .rows
            .iter()
            .filter(|row| row.which == Which::Queue);
        if !rows.any(|row| row.key == queue::FINISHED && row.asks) {
            self.said = Some(Said {
                key: queue::FINISHED,
                words: queue::NOTICE.into(),
                window: None,
                reply: None,
            });
        }
        true
    }

    fn paste(&mut self, text: &str) {
        let stopped = self.paste_stopped();
        // [screen.guard] A disconnect or a new revision can close Request info
        // between fragments. Never redirect its words into a saved draft.
        if stopped
            && let Some(notice) = &mut self.paste_notice
            && let Some(target) = &notice.private
            && (notice.discarded
                || self.parts[self.focus as usize].private_paste_target() != Some(target))
        {
            notice.discarded = true;
            return;
        }
        if self.replies.paste(text, !stopped) {
            return;
        }
        self.still_until = self.ms + HOLD;
        self.touched = true;
        self.pressed = None;
        self.quitting = false;
        self.scroll.follow();
        self.tiles.scroll.follow();
        self.missions.scroll.follow();
        (self.side.pointed, self.pointer) = (None, None);
        self.hush();
        let insert = |screen: &mut Self| {
            let cx = screen.cx(screen.focus);
            let field = &mut screen.parts[screen.focus as usize];
            if stopped {
                field.paste_fragment(text, &screen.home, &cx)
            } else {
                field.paste(text, &screen.home, &cx)
            }
        };
        if self.folded(self.focus) {
            self.move_to(Which::Prompt);
        }
        let mut did = insert(self);
        if did == Did::Pass && self.focus != Which::Prompt {
            self.move_to(Which::Prompt);
            did = insert(self);
        }
        self.done(self.focus, did);
    }

    fn tap(&mut self, col: u16, row: u16, arrived: u64) {
        self.still_until = self.ms + HOLD;
        self.touched = true;
        // The rows may have moved since the frame that the person saw. The tap is about that one.
        let before = self.unseen(arrived);
        let (frame, targets) = self.seen(arrived);
        let hit = targets::hit(frame, col, row);
        let empty = hit
            .is_none()
            .then(|| self.empty_tap_target(frame, targets, before, col, row, arrived))
            .flatten();
        let is = |check: fn(&Targets, usize, u64) -> bool| {
            hit.as_ref()
                .is_some_and(|hit| check(targets, hit.row, arrived))
        };
        let (settled, read) = (is(Targets::settled), is(Targets::has_read));
        let now = hit.as_ref().and_then(|hit| self.still_there(hit, before));
        if let Some(notice) = self.paste_notice.take() {
            let there = hit
                .as_ref()
                .is_some_and(|h| h.which == Which::Prompt && h.tap.0 == END_PASTE);
            if there
                || notice
                    .rows
                    .iter()
                    .any(|(y, cols)| *y == row && cols.contains(&col))
            {
                return;
            }
            if notice.stopped {
                // Keep the rest of the paste in this field.
                self.paste_notice = Some(notice);
                return;
            }
        }
        let repeated = self.pressed_again(arrived);
        self.pressed = Some(arrived);
        self.quitting = false;
        // Somebody aimed at what stood here before the words came.
        if self.unread.is_some_and(|since| !since.held(arrived)) {
            return;
        }
        let Some(hit) = hit else {
            if let Some(target) = empty {
                self.focus_empty_target(target);
            }
            return;
        };
        if hit.tap.0 == crate::defaults::ACCEPT && self.clipped_default(hit.which) {
            return;
        }
        // Starting and saving follow the same rule as their keys. A double tap
        // on "choose" must not send the draft when "start" takes its place.
        if hit.which == Which::Prompt
            && prompt::acts_on_choice(&hit.tap)
            && (repeated || !self.prompt_steady(arrived))
        {
            return;
        }
        let again = self
            .tapped
            .replace((arrived, hit.clone()))
            .is_some_and(|(at, last)| {
                arrived < at + HOLD
                    && (last.which, last.row, last.tap) == (hit.which, hit.row, hit.tap.clone())
            });
        // Typing and the board never wait, except for a board that a prompt has moved by coming
        // back. Elsewhere a double tap is one tap, except in a text input. A row that has just
        // moved under the finger is not what the person aimed at.
        let types = crate::cursor::Field::row_of(&hit.tap).is_some();
        let waits = match hit.which {
            Which::Prompt => self.prompt_unread(arrived) && !types && !settled,
            _ => again && !types || !settled,
        };
        if waits {
            return;
        }
        let Some(at) = now else {
            return;
        };
        if self.frame.rows[at].form == Form::Foot && self.selection_tap(&hit.tap.0, arrived) {
            return;
        }
        if hit.which == Which::Sessions && hit.tap.0 == "replies" {
            self.open_inbox();
            return;
        }
        let row = &self.frame.rows[at];
        if hit.which == Which::Prompt
            && prompt::paid::shortcut(&hit.tap).is_some()
            && (!settled
                || !row.key.starts_with(prompt::paid::ACTION)
                || !self.targets.settled(at, arrived)
                || !self.can_enter(false, arrived))
        {
            return;
        }
        if hit.which == Which::Prompt && row.key.starts_with("connection/") && !settled {
            return;
        }
        if hit.tap.0 == controls::SETTINGS && (row.form == Form::Rule || row.which == Which::Usage)
        {
            if settled && !again && self.connected() {
                self.done(Which::Prompt, Did::And(Then::Tap(Which::Usage, hit.tap)));
            }
            return;
        }
        if row.form == Form::Rule && row.key.starts_with("wake-") && hit.tap.0 != HIDDEN_COUNT {
            if settled
                && !again
                && self.connected()
                && !self
                    .asked
                    .values()
                    .any(|a| matches!(a.request, HomeRequest::SetWake { .. }))
                && let Some(request) = controls::wake_request(self.home.wake, &hit.tap.0)
            {
                self.ask(Which::Prompt, request);
            }
            return;
        }
        if row.form == Form::Rule && row.key == controls::PAGES && hit.tap.0 != HIDDEN_COUNT {
            if settled
                && !again
                && let Some(pages) = self.frame.pages
            {
                self.hush();
                pages.go(&mut self.scroll, &hit.tap.0);
            }
            return;
        }
        // Like the wheel, a page button scrolls the request as drawn. Moving
        // focus from below first could select a different request.
        if hit.which == Which::Queue
            && row.region == Region::Main
            && let Some(by) = controls::Pages::button(&hit.tap.0)
        {
            let cx = self.cx(Which::Queue);
            if self.parts[Which::Queue as usize].scroll_request(&row.key, by, &self.home, &cx) {
                self.hush();
            }
            return;
        }
        if row.form == Form::Foot && row.key == tabs::KEY {
            if settled && !again {
                self.switch_tab(&hit.tap.0);
            }
            return;
        }
        if row.key == HEAD && matches!(hit.tap.0.as_str(), sections::FOLD | sections::SHOW) {
            self.set_fold(hit.which, hit.tap.0 == sections::FOLD);
            return;
        }
        let (region, cut, whole) = (row.region, row.cut, row.tap.clone());
        let unread = row.is_unread();
        let count = hit.which == Which::Queue && hit.tap.0 == HIDDEN_COUNT;
        let lists =
            region == Region::Main && hit.which != Which::Prompt && !count && !row.key.is_empty();
        let mut item = self.frame.rows.iter().filter(|r| r.item() == row.item());
        let tapped = item.next().filter(|_| lists).map(|first| {
            let y = usize::from(first.y) + self.scroll.offset;
            (row.which, row.key.clone(), y)
        });
        // Until all words of a request have been in the preview, a tap on an answer only brings
        // them there, as one on the row does.
        let Some(tap) = read.then_some(hit.tap).or(whole) else {
            return;
        };
        if region == Region::Side && tap.0 == feed::LATEST && self.side.feed.showing() {
            self.side.feed.scroll(isize::MIN);
            return;
        }
        // A tap keeps the rows under the finger, except when the heading
        // selects a mission in the archive, possibly below the visible cards.
        let archive = region == Region::Tiles && hit.which == Which::Missions && row.key == HEAD;
        let scroll = self.scroll_of(region, hit.which);
        (scroll.free, scroll.tapped) = (!archive, None);
        // The tap may be about words that are out of view. They come into view first.
        let hidden = cut.above.filter(|_| hit.which != Which::Prompt);
        if let Some(offset) = hidden.or(cut.below.filter(|_| unread)) {
            scroll.offset = offset;
            return;
        }
        if unread {
            return;
        }
        scroll.tapped = tapped;
        if region != Region::Side {
            // A finger doesn't point before it taps.
            self.side.pointed = None;
            // Only a card in Updates should return the reader to the feed.
            self.side.feed.hide();
        }
        self.hush();
        if count && let Some(open) = self.open.filter(|which| *which != Which::Queue) {
            // Moving the highlight alone leaves the list open. The first Esc can
            // clear a search or go back from a question about a login.
            let esc = Key::plain(Code::Esc);
            self.offer(open, esc, arrived);
            if self.parts[open as usize].open() {
                self.offer(open, esc, arrived);
            }
        }
        if count {
            // Reach the queue without activating its first row. That row can
            // be the button that dismisses a returned answer.
            self.scroll = Scroll::default();
            self.set_fold(Which::Queue, false);
            self.move_from(Which::Queue, From::Above);
            return;
        }
        self.set_fold(hit.which, false);
        // The preview can belong to another part until focus moves. Only
        // credit the request with a preview that was present for this tap.
        let drawn = (hit.which == Which::Queue).then(|| self.cx(hit.which));
        self.move_to(hit.which);
        // On a phone, focusing Usage already opens its tab. Opening the
        // full list inside it would add a second Esc on the way back.
        if self.tab.is_some() && hit.which == Which::Usage && tap.0 == usage::COMPACT {
            return;
        }
        let cx = drawn.map_or_else(
            || self.cx(hit.which),
            |cx| Cx {
                focused: true,
                ..cx
            },
        );
        let did = self.parts[hit.which as usize].tap_at(&tap, hit.cell, &self.home, &cx);
        self.done(hit.which, did);
    }

    /// Which part's text field owns a tap that missed every row and button.
    fn empty_tap_target(
        &self,
        frame: &Frame,
        targets: &Targets,
        before: Option<&(Frame, Targets)>,
        col: u16,
        row: u16,
        arrived: u64,
    ) -> Option<Which> {
        if frame.cols != self.cols
            || row >= self.high()
            || self.starting()
            || self.open == Some(Which::Setup)
        {
            return None;
        }
        let same_in_current =
            |idx: usize| -> bool {
                let Some((was_frame, was_targets)) = before else {
                    return true;
                };
                let was = &was_frame.rows[idx];
                self.frame.rows.iter().enumerate().any(|(at, r)| {
                    r.item() == was.item() && self.targets.same(at, was_targets, idx)
                })
            };
        match self.columns.region(col) {
            Region::Side => None,
            Region::Tiles => {
                if row < self.head_rows()
                    || !self.parts[Which::Sessions as usize]
                        .has_input(&self.home, &self.cx(Which::Sessions))
                {
                    return None;
                }
                let search = frame.rows.iter().enumerate().find(|(_, r)| {
                    r.region == Region::Tiles && r.which == Which::Sessions && r.cursor.is_some()
                });
                let (idx, _) = search?;
                (targets.settled(idx, arrived) && same_in_current(idx)).then_some(Which::Sessions)
            }
            Region::Main => {
                if col >= self.columns.main.end() {
                    return None;
                }
                let non_empty =
                    |r: &Row| !r.spots.is_empty() || r.tap.is_some() || r.form != Form::Row;
                let list_y = frame
                    .rows
                    .iter()
                    .find(|r| {
                        r.region == Region::Main
                            && r.y < self.high()
                            && r.which == Which::Prompt
                            && r.key == LIST
                    })
                    .map(|r| r.y);
                match frame.at(col, row).map(|i| &frame.rows[i]) {
                    Some(r)
                        if non_empty(r)
                            && r.which == Which::Prompt
                            && list_y.is_none_or(|ly| r.y < ly) =>
                    {
                        Some(Which::Prompt)
                    }
                    Some(r) if non_empty(r) && r.key == "empty" => Some(Which::Prompt),
                    Some(r) if non_empty(r) => None,
                    _ => {
                        let body = |(_, r): &(usize, &Row)| {
                            r.region == Region::Main && r.y < self.high() && non_empty(r)
                        };
                        let above = frame
                            .rows
                            .iter()
                            .enumerate()
                            .filter(body)
                            .filter(|(_, r)| r.y < row)
                            .max_by_key(|(_, r)| r.y);
                        let below = frame
                            .rows
                            .iter()
                            .enumerate()
                            .filter(body)
                            .filter(|(_, r)| r.y > row)
                            .min_by_key(|(_, r)| r.y);
                        if list_y.is_some() && below.is_some_and(|(_, b)| b.which == Which::Prompt)
                        {
                            return None;
                        }
                        match above {
                            None => Some(Which::Prompt),
                            Some((_, r)) if r.which == Which::Prompt || r.key == "empty" => {
                                Some(Which::Prompt)
                            }
                            Some((idx, r)) if r.which == Which::Queue => {
                                if !targets.settled(idx, arrived) || !same_in_current(idx) {
                                    return None;
                                }
                                if self.parts[Which::Queue as usize]
                                    .has_input(&self.home, &self.cx(Which::Queue))
                                {
                                    return Some(Which::Queue);
                                }
                                let gap = below
                                    .map_or(self.high(), |(_, b)| b.y)
                                    .saturating_sub(r.y + 1);
                                (gap >= 2 && self.open.is_none()).then_some(Which::Prompt)
                            }
                            Some((idx, r)) if r.which == Which::Sessions => {
                                if targets.settled(idx, arrived)
                                    && same_in_current(idx)
                                    && self.parts[Which::Sessions as usize]
                                        .has_input(&self.home, &self.cx(Which::Sessions))
                                {
                                    return Some(Which::Sessions);
                                }
                                let gap = below
                                    .map_or(self.high(), |(_, b)| b.y)
                                    .saturating_sub(r.y + 1);
                                (gap >= 2 && self.open.is_none()).then_some(Which::Prompt)
                            }
                            Some((_, r)) => {
                                let gap = below
                                    .map_or(self.high(), |(_, b)| b.y)
                                    .saturating_sub(r.y + 1);
                                (gap >= 2 && self.open.is_none()).then_some(Which::Prompt)
                            }
                        }
                    }
                }
            }
        }
    }

    fn focus_empty_target(&mut self, target: Which) {
        let cx = self.cx(target);
        if !self.parts[target as usize].has_input(&self.home, &cx) {
            return;
        }
        if target == Which::Sessions && self.has_tiles() {
            self.tiles.scroll.follow();
            self.missions.scroll.follow();
        } else {
            self.scroll.follow();
        }
        self.side.pointed = None;
        self.hush();
        if self.focus != target {
            if self.focus == Which::Sessions && self.has_tiles() && self.back == Some(target) {
                self.go_back();
            } else if target == Which::Queue {
                self.move_from(Which::Queue, From::Above);
            } else {
                self.move_to(target);
            }
        }
        let cx = self.cx(target);
        if self.parts[target as usize].focus_input(&self.home, &cx) {
            self.selection.beside();
        }
    }

    /// The row of this frame that the tap is about. If it hit the frame `before` this one, the
    /// same row has to be in both.
    fn still_there(&self, hit: &Hit, before: Option<&(Frame, Targets)>) -> Option<usize> {
        let Some((frame, targets)) = before else {
            return Some(hit.row);
        };
        let was = &frame.rows[hit.row];
        // The last row is about the highlight.
        let about = |frame: &Frame| {
            let row = &frame.rows[frame.target()?];
            Some((row.region, row.which, row.key.clone()))
        };
        if was.form == Form::Foot && about(frame) != about(&self.frame) {
            return None;
        }
        self.frame.rows.iter().enumerate().position(|(at, row)| {
            let mut taps = row.spots.iter().map(|spot| &spot.tap).chain([&row.tap]);
            row.item() == was.item()
                && taps.any(|tap| tap.as_ref() == Some(&hit.tap))
                && (hit.which == Which::Prompt || self.targets.same(at, targets, hit.row))
        })
    }

    /// The person's editor closed. Without text, nothing was saved, and `words` say why.
    pub fn edited(&mut self, part: Which, text: Result<String, String>) {
        self.stale = true;
        match text {
            Ok(text) => {
                let cx = self.cx(part);
                let did = self.parts[part as usize].edited(text, &self.home, &cx);
                self.done(part, did);
            }
            Err(words) => self.say(words, None),
        }
    }

    // ---- What the daemon does ----

    // [queue.changed] Ordinary updates wait for a pause in typing. A lost
    // connection or a suspended poll must disable the answer before Enter.
    fn interrupts_form(&self, from: &FromDaemon) -> bool {
        let active = |n: &Need| n.decision.is_some() || client_form(n) && n.reply != Reply::Pane;
        let suspended = |next: &Need| {
            queue::suspended_form(next)
                && self
                    .home
                    .needs
                    .iter()
                    .any(|n| n.id == next.id && n.seen == next.seen && active(n))
        };
        match from {
            FromDaemon::Offline { .. } => {
                self.inbox.is_some() || self.home.needs.iter().any(active)
            }
            FromDaemon::Event(HomeEvent::All(home)) => home.needs.iter().any(suspended),
            FromDaemon::Event(HomeEvent::Change(change)) => {
                let version = match self.held.back() {
                    Some(FromDaemon::Event(HomeEvent::All(home))) => home.version,
                    Some(FromDaemon::Event(HomeEvent::Change(last))) => last.version,
                    _ => self.home.version,
                };
                if version.checked_add(1) != Some(change.version) {
                    return self.home.needs.iter().any(active);
                }
                change.needs.iter().flatten().any(suspended)
            }
            _ => false,
        }
    }

    pub fn daemon(&mut self, from: FromDaemon, ms: u64) {
        self.ms = ms;
        match from {
            FromDaemon::Event(_) | FromDaemon::Offline { .. } => {
                let interrupt = ms < self.still_until && self.interrupts_form(&from);
                self.held.push_back(from);
                if interrupt {
                    self.take_in(ms);
                }
                self.settle(ms);
            }
            other => self.receive(other, ms),
        }
    }

    /// Takes in what waited, once the screen has been still for a moment.
    pub fn settle(&mut self, ms: u64) {
        self.ms = ms;
        if self.side.feed.wake(ms) {
            (self.by_daemon, self.stale) = (true, true);
        }
        if self.update_until.is_some_and(|end| ms >= end) {
            self.update_until = None;
            self.stale = true;
        }
        self.send_look();
        if self.letters.wake_at().is_some_and(|due| ms >= due) {
            self.letters_count();
        }
        self.pull();
        if ms >= self.still_until {
            self.take_in(ms);
        }
        self.poll_detail();
        self.try_show_need();
        self.try_reveal();
        if self.prompt_due().is_some_and(|due| ms >= due) {
            // Something may be about to cover it.
            self.catch_up();
            if self.prompt_in_view() {
                let cx = self.cx(Which::Prompt);
                self.parts[Which::Prompt as usize].put_back(&self.home, &cx);
                self.came_back = Some(Since::Pending);
                (self.by_daemon, self.stale) = (true, true);
            }
        }
        if ms >= self.still_until && self.words_due.is_some_and(|due| ms >= due) {
            (self.by_daemon, self.stale) = (true, true);
        }
    }

    fn take_in(&mut self, ms: u64) {
        while let Some(event) = self.held.pop_front() {
            let selected = matches!(&event, FromDaemon::Event(HomeEvent::Change(change))
                if self.reading_session().is_some_and(|id| change.recent.iter().any(|r| r.session == id)));
            if !selected && self.away.is_none() && only_words(&event) {
                // vapord already settles ordinary tool labels before sending them.
                let pace = if self.elsewhere { GLANCE } else { WORDS };
                self.words_due = Some(ms.max(self.words_at + pace));
            } else {
                (self.by_daemon, self.stale) = (true, true);
            }
            self.receive(event, ms);
        }
        if let Some(away) = &mut self.away
            && away.say_at.take_if(|at| ms >= *at).is_some()
        {
            (self.by_daemon, self.stale) = (true, true);
        }
    }

    /// Events deferred while the person types count against the feed limit.
    pub(crate) fn holds_feed_events(&self) -> bool {
        !self.held.is_empty()
    }

    pub(crate) fn missed_feed(&mut self) {
        self.lost_feed();
        self.missed = true;
    }

    fn lost_feed(&mut self) {
        #[cfg(feature = "desktop")]
        {
            self.desktop_pin = None;
            self.desktop_browser = None;
            self.desktop_reader_epoch = self.desktop_reader_epoch.wrapping_add(1);
            self.desktop_visits = Default::default();
            if let Some(ticket) = &mut self.desktop_delivery {
                ticket.interrupt();
            }
        }
        self.said.take_if(|said| said.window.is_some());
        self.activity = activity::Activity::default();
        self.live_needs = LiveNeeds::Waiting;
        self.reveal.cancel();
        self.rex_needs.interrupted(self.ms);
        self.disconnect_inbox();
        // [work.request] Only a live feed can say what to do next.
        self.home.work.clear();
        self.home.work_status = Default::default();
        self.replies.disconnected();
        self.idle.cancel();
        if self.home.needs.iter().any(client_form) {
            hide_client_forms(&mut self.home.needs);
            let cx = self.cx(Which::Queue);
            self.parts[Which::Queue as usize].changed(&self.home, &cx);
        }
        (self.by_daemon, self.stale) = (true, true);
    }

    fn receive(&mut self, event: FromDaemon, ms: u64) {
        match event {
            FromDaemon::Offline { words, stuck } => {
                self.lost_feed();
                // A wake request belongs to that service. A fresh feed owns the switches.
                self.asked
                    .retain(|_, asked| !matches!(asked.request, HomeRequest::SetWake { .. }));
                let waits = match self.away.take() {
                    Some(away) => away.say_at,
                    None => Some(ms + PATIENCE),
                };
                let say_at = waits.filter(|_| !stuck);
                self.away = Some(Away {
                    words,
                    stuck,
                    say_at,
                });
            }
            FromDaemon::Restart => {
                #[cfg(feature = "desktop")]
                {
                    self.desktop_pin = None;
                    self.desktop_browser = None;
                    self.desktop_reader_epoch = self.desktop_reader_epoch.wrapping_add(1);
                    self.desktop_visits = Default::default();
                }
                // The feed has stopped trying. Clear even a notice still waiting
                // for the person to stop typing.
                self.held
                    .retain(|e| !matches!(e, FromDaemon::Offline { .. }));
                self.away = None;
                (self.by_daemon, self.stale) = (true, true);
                self.effects.push(Effect::End(Exit::Restart));
            }
            FromDaemon::Event(event) => {
                self.away = None;
                self.change(event);
            }
            FromDaemon::Reply(number, reply) => self.reply(number, reply),
        }
    }

    /// Somebody speaks into one of the parts.
    pub(crate) fn is_busy(&self) -> bool {
        self.replies.voice.is_open() || self.parts.iter().any(|part| part.is_busy())
    }

    /// Closes an open microphone, whichever part has it. What was said stays there.
    pub(crate) fn close_voice(&mut self) -> bool {
        let mut open = self.replies.hush();
        for part in &mut self.parts {
            open |= part.hush();
        }
        open
    }

    /// Setup or the folder picker learned something about this computer.
    pub fn learned(&mut self, ms: u64) {
        self.replies.hear();
        self.ms = ms;
        // What somebody says is their own doing, like a key, so Enter needn't wait after it.
        self.by_daemon |= !self.is_busy();
        self.stale = true;
        // What a thread has read or heard is for one of these two.
        for which in [Which::Prompt, Which::Queue] {
            let cx = self.cx(which);
            self.parts[which as usize].changed(&self.home, &cx);
        }
        self.welcome();
    }

    /// Someone new starts with the button that adds a harness, and then with what Vapor does by
    /// itself. That list doesn't interrupt anybody: who does something finds it as one row.
    fn welcome(&mut self) {
        if !self.touched && self.starting() {
            self.move_to(Which::Setup);
        }
        let setup = &mut self.parts[Which::Setup as usize];
        if self.focus != Which::Setup && setup.open() {
            setup.leave();
        }
        self.keep_focus();
    }

    /// The first login is there, or the person kept the list. The prompt is the next step, also
    /// when setup asks something else.
    fn go_on(&mut self, was_starting: bool) {
        if was_starting && !self.starting() && self.focus == Which::Setup {
            self.return_to_prompt();
        }
    }

    fn change(&mut self, event: HomeEvent) {
        let was_starting = self.starting();
        let previous = self.home.update.clone();
        let keep_previews = |messages: &mut [vapor_proto::home::Recent], selected: Option<&str>| {
            // A full read can finish after the person switches to another row.
            for recent in messages {
                if selected != Some(&recent.session) {
                    recent.keep_preview();
                }
            }
        };
        match event {
            HomeEvent::All(mut home) => {
                self.disconnect_inbox();
                self.activity = activity::Activity::default();
                keep_previews(&mut home.recent, self.reading_session());
                self.idle.cancel();
                self.replies.disconnected();
                self.home = *home;
                self.live_needs = LiveNeeds::Changed;
                self.known = true;
                self.missed = false;
                self.look.reset |= self.look.sent.take().is_some_and(|look| !look.is_empty());
            }
            HomeEvent::Change(_) if self.missed => return,
            HomeEvent::Change(mut change) => {
                if let Some(inbox) = &mut self.inbox {
                    // A live Rex pane can finish a turn while Replies is
                    // open. No session preview is subscribed at this point.
                    inbox.changed |= change.closed.is_some()
                        || !change.gone.is_empty()
                        || change
                            .recent
                            .iter()
                            .any(|r| r.turn.is_some_and(|t| t.answered))
                        || change.sessions.iter().any(|s| {
                            s.mission.is_none()
                                && s.state == SessionState::Done
                                && self.home.session(&s.id).is_none_or(|old| {
                                    old.state != s.state || old.updated != s.updated
                                })
                        });
                }
                // [sessions.open] Drop the preview from the live turn before
                // applying the final answer, which may arrive in the same event.
                for session in change.sessions.iter().filter(|s| s.finished()) {
                    if self
                        .home
                        .session(&session.id)
                        .is_none_or(|s| !s.finished() || s.updated != session.updated)
                    {
                        self.home.recent.retain(|r| r.session != session.id);
                    }
                }
                keep_previews(
                    &mut change.recent,
                    self.look.sent.as_ref().and_then(InView::selected),
                );
                if let Some(needs) = &change.needs {
                    self.idle.observe(self.ms, &self.home.needs, needs);
                    self.activity.requests(self.ms, &self.home.needs, needs);
                    if self.live_needs != LiveNeeds::Waiting {
                        self.live_needs = LiveNeeds::Changed;
                    }
                }
                // A delta on a new connection cannot extend a previous snapshot.
                if self.live_needs == LiveNeeds::Waiting || self.home.apply(*change).is_err() {
                    self.missed_feed();
                    self.effects.push(Effect::Reopen);
                    return;
                }
            }
        }
        // A later snapshot may arrive before the next desktop projection.
        // Withdraw the copy as soon as the original session goes away.
        #[cfg(feature = "desktop")]
        self.desktop_pin
            .take_if(|pin| pin.session(&self.home).is_none());
        self.dismiss_old_window_hint();
        self.reveal.retain(&self.home);
        self.pin_finished();
        if self.home.update != previous {
            self.update_until =
                (self.home.update != Update::Quiet).then_some(self.ms.saturating_add(10_000));
        }
        for which in ALL {
            let cx = self.cx(which);
            self.parts[which as usize].changed(&self.home, &cx);
        }
        self.go_on(was_starting);
        self.welcome();
    }

    pub(crate) fn ephemeral(&self, number: u64) -> bool {
        self.asked
            .get(&number)
            .is_some_and(|a| matches!(a.request, HomeRequest::Input { .. }))
    }

    fn reply(&mut self, number: u64, reply: HomeReply) {
        let Some(Asked { part, request }) = self.asked.remove(&number) else {
            return;
        };
        #[cfg(feature = "desktop")]
        let reply = {
            let mut reply = reply;
            if let Some(ticket) = &mut self.desktop_delivery {
                ticket.observe(number, &mut reply);
            }
            reply
        };
        if self.finished_reply(number, &reply) {
            return;
        }
        if let HomeRequest::ArchivePane { session, seen } = request {
            self.archive_reply(&session, seen, reply);
            return;
        }
        if let HomeRequest::Input { action } = request {
            (self.by_daemon, self.stale) = (true, true);
            self.replies.receive(number, action, reply, self.ms);
            return;
        }
        if let HomeRequest::Replies { action } = request {
            self.receive_inbox(number, action, reply);
            return;
        }
        if self.replies.open()
            && part == Which::Sessions
            && let HomeRequest::Open { session, .. } = &request
            && let HomeReply::Refused { say, .. } = &reply
        {
            (self.by_daemon, self.stale) = (true, true);
            self.replies.note(session, say.clone());
            return;
        }
        if let HomeRequest::ShowNeed { need, seen, .. } = &request {
            self.need_shown(number, need, seen, reply);
            return;
        }
        if let HomeRequest::SetWake { to, .. } = &request {
            use vapor_proto::home::WakeMode;
            let words = match reply {
                HomeReply::Refused { say, .. } => say,
                HomeReply::Done => match to {
                    WakeMode::Automatic => "Vapor keeps this computer awake during work.".into(),
                    WakeMode::Awake => "Awake until you turn it off. The display can sleep.".into(),
                    WakeMode::Unlocked => {
                        "The display stays on while idle. Your Mac can lock for other reasons."
                            .into()
                    }
                },
                _ => "Check the Keep awake switch and try again.".into(),
            };
            self.say(words, Some(Since::Pending));
            self.stale = true;
            return;
        }
        if let HomeRequest::Start { key, .. }
        | HomeRequest::StartInProject { key, .. }
        | HomeRequest::StartOpenRouter { key, .. } = &request
            && self.side.start.as_ref() == Some(key)
        {
            self.side.start = match &reply {
                HomeReply::Started { id } => Some(id.clone()),
                _ => None,
            };
        }
        (self.by_daemon, self.stale) = (true, true);
        let draft = matches!(reply, HomeReply::Draft { .. });
        let part = if draft { Which::Prompt } else { part };
        let was_starting = self.starting();
        let cx = self.cx(part);
        let did = self.parts[part as usize].reply_to(&request, reply, &self.home, &cx);
        let restored = draft && matches!(did, Did::And(Then::Focus(Which::Prompt)));
        #[cfg(feature = "desktop")]
        if draft && let Some(ticket) = &mut self.desktop_delivery {
            ticket.restored(number, restored);
        }
        if restored {
            self.return_to_prompt();
            return;
        }
        if let Did::And(Then::Say(words)) = did {
            self.say(words, Some(Since::Pending));
            self.keep_focus();
        } else {
            self.done(part, did);
        }
        self.go_on(was_starting);
    }

    // ---- What follows ----

    fn done(&mut self, part: Which, did: Did) {
        if let Did::And(then) | Did::Letter(Some(then)) = did {
            match then {
                Then::Detail(id) => self.read_session(id),
                Then::ReadMessage { session, request } => self.read_from(session, Some(request)),
                Then::Ask(request) => self.ask(part, request),
                Then::Focus(which) => {
                    self.set_fold(which, false);
                    self.move_to(which);
                }
                Then::Tap(which, tap) => {
                    self.set_fold(which, false);
                    self.move_to(which);
                    let cx = self.cx(which);
                    let did = self.parts[which as usize].tap(&tap, &self.home, &cx);
                    self.done(which, did);
                }
                Then::Say(words) => self.say(words, None),
                Then::SignIn { request, opened } => {
                    let words = if opened {
                        "Follow the steps in the sign-in window."
                    } else {
                        "Enter codes on the sign-in page. Esc returns to the prompt."
                    };
                    self.said = Some(Said {
                        key: CHOICE,
                        words: words.into(),
                        window: Some(request),
                        reply: opened.then_some(Since::Pending),
                    });
                    self.dismiss_old_window_hint();
                }
                Then::Edit(text) => self.effects.push(Effect::Edit(part, text)),
                Then::Keys => self.help = Some(help::Help::default()),
                Then::Quit => self.effects.push(Effect::End(Exit::Quit)),
            }
        }
        self.keep_focus();
    }

    fn ask(&mut self, part: Which, mut request: HomeRequest) {
        if part == Which::Queue {
            self.track_reveal(&request);
        }
        if let HomeRequest::Open { from, .. } = &mut request {
            *from = from.take().or_else(|| self.block.clone());
        }
        if let HomeRequest::FindClosed { words } = &request {
            // Both the list and the wide search ask again when the field clears.
            self.searching = !words.is_empty();
            // Only the newest search still matters.
            self.asked.retain(|_, a| {
                !(a.part == part && matches!(a.request, HomeRequest::FindClosed { .. }))
            });
        }
        if let HomeRequest::Start { key, choice, .. }
        | HomeRequest::StartInProject { key, choice, .. }
        | HomeRequest::StartOpenRouter {
            key,
            choice,
            review: Some(_),
            ..
        } = &request
        {
            // The daemon uses the prompt's key as the session ID. The feed can arrive
            // before the reply that names it.
            let session = part == Which::Prompt
                && self.focus == part
                && matches!(choice.target, Target::Model(_));
            self.side.start = session.then(|| key.clone());
            self.effects.push(Effect::Started);
        }
        self.asked_so_far += 1;
        let asked = Asked {
            part,
            request: request.clone(),
        };
        self.asked.insert(self.asked_so_far, asked);
        self.effects.push(Effect::Ask(self.asked_so_far, request));
    }

    pub(crate) fn bug_failed(&mut self) {
        self.say(
            "Run `vapor bug` in a terminal for the GitHub link.".into(),
            Some(Since::Pending),
        );
        self.stale = true;
    }

    pub(crate) fn draft_lost(&mut self) {
        self.say(
            "Vapor couldn't keep your draft.".into(),
            Some(Since::Pending),
        );
    }

    fn say(&mut self, words: String, reply: Option<Since>) {
        self.said = Some(Said {
            key: CHOICE,
            words,
            window: None,
            reply,
        });
    }

    fn dismiss_old_window_hint(&mut self) {
        self.said.take_if(|said| {
            said.window.as_ref().is_some_and(|version| {
                self.live_needs == LiveNeeds::Waiting
                    || !self.home.needs.iter().any(|need| queue::is(need, version))
            })
        });
    }

    fn hush(&mut self) {
        self.update_until = None;
        self.said.take_if(|said| match said.reply {
            None => true,
            Some(Since::Pending) => false,
            Some(Since::Shown(at)) => self.ms.saturating_sub(at) >= READ,
        });
    }

    fn move_to(&mut self, which: Which) {
        if which == self.focus {
            return;
        }
        let order = self.order();
        let place = |which| order.iter().position(|w| *w == which);
        let from = if place(which) > place(self.focus) {
            From::Above
        } else {
            From::Below
        };
        self.move_from(which, from);
    }

    fn move_from(&mut self, which: Which, from: From) {
        self.let_go();
        // The queue can keep its place while the highlight is away, but nobody speaks into it.
        self.parts[self.focus as usize].hush();
        self.side.start = None;
        if self.in_grid(which) && self.has_tiles() {
            self.set_fold(which, false);
            // The part keeps its place, so that the highlight can go back there. Only what is
            // open under the prompt closes at once.
            if !self.in_grid(self.focus) {
                self.back = Some(self.focus);
            }
            // A detail that the grid replaces must release its actions too.
            let previous = &mut self.parts[self.focus as usize];
            if self.focus == Which::Prompt || previous.inspected().is_some() {
                previous.leave();
            }
        } else {
            self.parts[self.focus as usize].leave();
            if let Some(back) = self.back.take() {
                self.parts[back as usize].leave();
            }
        }
        self.focus = which;
        if !self.on_page(which) {
            self.tab = Some(which);
            self.scroll = Scroll::default();
        }
        self.prompt_returned = None;
        let cx = self.cx(which);
        self.parts[which as usize].enter(from, &self.home, &cx);
    }

    /// Moves the highlight to the next part that shows something.
    fn step(&mut self, down: bool) {
        let open = self.open_part().filter(|_| self.alone);
        let shown: Vec<_> = self
            .order()
            .into_iter()
            .filter(|which| {
                let beside = self.in_grid(*which) && self.has_tiles();
                let under = open.is_none_or(|open| open == *which) || beside;
                [Which::Prompt, self.focus].contains(which) || under && self.shows(*which)
            })
            .collect();
        let at = shown.iter().position(|w| *w == self.focus).unwrap_or(0);
        let next = if down {
            shown.get(at + 1)
        } else {
            at.checked_sub(1).and_then(|i| shown.get(i))
        };
        let Some(next) = next.copied() else {
            return;
        };
        self.move_to(next);
        if self.in_grid(next) && !self.folded(next) {
            let places = &self.grid(next).wall.places;
            let place = if down { places.first() } else { places.last() };
            if let Some(key) = place.map(|place| place.key.clone()) {
                self.go_to(next, &key);
            }
        }
    }

    /// A part that has nothing left to show can't keep the highlight.
    fn keep_focus(&mut self) {
        self.measure();
        // The reader keeps the session draft visible after the last tile closes.
        // Reconcile the list underneath only when the person goes back.
        if self.replies.open() {
            self.move_to(Which::Sessions);
            return;
        }
        if self.focus != Which::Prompt && !self.shows(self.focus) {
            self.return_to_prompt();
        }
    }

    /// Enter may still be meant for the part that just disappeared.
    fn return_to_prompt(&mut self) {
        self.move_to(Which::Prompt);
        self.prompt_returned = Some(Since::Pending);
        self.touched = false;
    }
}

/// The item of the queue for a request.
fn request(need: &Need) -> Item {
    (Which::Queue, need.id.clone())
}

/// This item of the queue is about that request. Each version and each page of a request can
/// have a key of its own, which starts with the ID.
fn is_about(key: &str, need: &Need) -> bool {
    let rest = key.strip_prefix(need.id.as_str());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Nothing changed but what the sessions say.
fn only_words(from: &FromDaemon) -> bool {
    let FromDaemon::Event(HomeEvent::Change(change)) = from else {
        return false;
    };
    let HomeChange {
        version: _,
        rex: None,
        groups: None,
        sessions,
        gone,
        chapters,
        closed: None,
        recently_closed: None,
        settings: None,
        wake: None,
        update: None,
        needs: None,
        missions: None,
        fuel: None,
        work: None,
        work_status: None,
        usage: None,
        models: None,
        choices: None,
        recent,
        live,
    } = &**change
    else {
        return false;
    };
    // A switch, an error, or a stop takes precedence over the label it replaced.
    if live
        .iter()
        .any(|n| n.live.is_empty() || activity::interrupts(&n.live))
    {
        return false;
    }
    let words = !recent.is_empty() || !live.is_empty();
    words && sessions.is_empty() && gone.is_empty() && chapters.is_empty()
}

/// How many of a part's rows are its heading.
fn heading(lines: &[Line]) -> usize {
    lines.iter().filter(|line| line.key == HEAD).count()
}

/// The words in at most this many rows.
fn few(words: &str, width: usize, most: usize) -> Vec<(String, Join)> {
    let mut rows = flow(words, width, 0);
    if rows.len() > most {
        rows.truncate(most);
        if let Some((last, _)) = rows.last_mut() {
            *last = cut(&format!("{last}…"), width);
        }
    }
    rows
}

/// Puts words in the place of the choice line, or under the prompt when that is hidden.
fn speak(head: &mut Vec<Line>, words: Vec<Line>) {
    match head.iter().position(|l| l.key == CHOICE) {
        Some(at) if !words.is_empty() => {
            head.splice(at..=at, words);
        }
        _ => head.extend(words),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod whole;
