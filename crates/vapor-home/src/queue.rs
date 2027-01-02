// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What needs you. The item with the highlight is open, with its request and its answers. The
//! ones after it have a row each, and the heading has the count of them all. A wide pane has all
//! of a request in the preview.
//!
//! Only Enter and a tap answer. Long requests scroll above their answers, or stand beside
//! them in the preview. The selected action works from any page.

pub mod below;
mod reveal;
pub use reveal::QuestionStatus;
use reveal::{OPENING, Revealing};
pub(crate) use reveal::{codex_question, display_text, reveal_button};
mod decision;

use crate::controls::{ChoiceRows, PageFocus, Pages, page_key};
use crate::cursor::{Field, Typed};
use crate::dictation::{Dictation, End, Taps};
use crate::fit::{self, Token};
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, Form, From, Ground, HEAD, Head, Join, Key, Line, Part, Piece,
    ScrollBy, Stick, Tap, Then, Tone, Which, age, flow, wrap,
};
use crate::voice::{State, Voice};
use crate::{markdown, tiles};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use vapor_proto::home::{
    Answer, Given, Home, HomeReply, HomeRequest, Login, Moment, MomentKind, Need, NeedKind,
    REVEAL_QUESTION, Recent, Refusal, Reply, Secs, Session, SessionSection, SessionState,
    question_control,
};

/// The daemon's name for an answer in the person's own words.
const OTHER: &str = "other";
/// Short requests get these rows even before the screen shares out its spare space.
const SHORT: usize = 6;
/// Where a side preview shows the rest, keep these rows and a count.
const START: usize = 2;
/// The sign before a title and the space after it. What belongs to the item stands under the
/// title.
const INDENT: u16 = 2;
/// Cells that a title keeps before the words beside it give way.
const TITLE: usize = 24;
const BRIEF_COMPLETE: &str = "Brief complete";
pub(crate) const RESULTS: &str = "Mission results";
/// The seconds before an asker stops waiting in which the time has a warm color.
const LAST: Secs = 10;
/// With fewer rows than this for the queue, the other parts need them more than its next items.
const LOW: u16 = 12;
/// What an empty field for an answer says.
const HINT: &str = "Write an answer";
const FULL: &str = "The field is full, and the last words aren't in it.";
pub(crate) const FINISHED: &str = "finished";
pub(crate) const NOTICE: &str = "It no longer waits for an answer. Esc closes this.";
const CLOSE_FINISHED: &str = "close-finished";
/// A tap on one of the voice's keys is that key.
const KEYS: [(&str, Code); 3] = [("F2", Code::F2), ("Esc", Code::Esc), ("Enter", Code::Enter)];
/// Rows of a written answer that show at once.
const WRITTEN: u16 = 4;
/// An answer that went out hides its item for this many seconds at most. The daemon takes the
/// item away long before, and an item must never stay hidden when it still waits.
const HIDE: Secs = 10;
/// "All clear" stands for one second and what was left of the one before.
const CLEAR: Secs = 2;
/// After an answer that opened a window. Without it, the item looks as if nothing had happened.
const GOES_ON: &str = "The item goes away when it's done.";
/// For an item that no single key may answer.
const CHOOSE: &str = "Press ← or → to choose an answer first.";
/// The same when the answers take several rows.
const CHOOSE_ROWS: &str = "Press ←, ↓, or → to choose an answer first.";
/// Tap key for opening macOS Microphone settings when dictation permission is denied.
const MICROPHONE_TAP: &str = "microphone-settings";

#[derive(Debug, Default)]
pub struct Queue {
    /// Shows every item.
    open: bool,
    /// Extra room for the selected request, after its controls and the other items.
    spare: usize,
    /// The item with the highlight and its version, and its place, in case it goes away.
    at: Option<(String, String)>,
    index: usize,
    /// An expanded question before the person enters the queue. It has
    /// no keyboard focus, draft, or saved position.
    expanded: Option<(String, String)>,
    /// Which of the item's choices is highlighted, once the person has moved.
    on: Option<Choice>,
    /// A request that came forward by itself takes no default answer.
    neutral: Option<(String, String)>,
    revealing: Option<Revealing>,
    /// The ticked answers of each version of an item.
    ticked: HashMap<(String, String), Vec<usize>>,
    /// The person reads the item by itself.
    page: Option<PageFocus>,
    /// The first visible line in the list, for this version and wrap width.
    scroll: Option<(String, usize)>,
    /// What is typed goes to the answer.
    writing: bool,
    written: HashMap<(String, String), Field>,
    /// [queue.person-answers] A follow-up never occupies the answer field.
    decisions: decision::Decisions,
    /// The space in the client editor for the draft of this revision.
    draft_room: HashMap<(String, String), (usize, usize)>,
    /// A read is local to this screen and cannot submit an answer.
    reading: Option<Box<Opening>>,
    /// Titles of refused answers that can still be tried again. The update
    /// that removes the question may be waiting for a pause in the typing.
    refused: HashMap<(String, String), String>,
    from: String,
    /// An open field or a refused answer stays with its old title. More than one
    /// answer can come back while the person is still reading the first.
    finished: VecDeque<Left>,
    sent: Vec<Sent>,
    /// Items that the person put off here, in this order, and their versions.
    later: Vec<(String, String)>,
    /// When the askers stop waiting that have an end.
    ends: Vec<Secs>,
    /// The last item was answered here. Until this time the heading says so, above as many
    /// empty rows as the item had.
    clear: Option<(Secs, usize)>,
    voice: Dictation,
    /// The version of the item whose answer the person speaks. It stays until the last words
    /// have come.
    spoken: Option<(String, String)>,
    /// Why nothing listens any more, until the next key.
    unheard: Option<String>,
    /// The field has words that nobody confirmed, and the screen doesn't know it so far.
    misheard: bool,
    /// An answer that goes out by itself, because Enter was pressed before its last words came.
    wish: Option<HomeRequest>,
    /// The items stand below the session that asks. Nothing else has a use for the keys there.
    below: bool,
    /// There, words whose question is gone wait behind what the session still asks. Whoever is
    /// at them keeps them in front.
    behind: bool,
}

/// The place in an answer survives even if the next program cannot read the old feed.
#[derive(serde::Serialize, serde::Deserialize)]
struct Place {
    version: (String, String),
    from: String,
    choice: Option<Choice>,
    page: Option<PageFocus>,
    writing: bool,
    open: bool,
}

/// [queue.person-answers] Keep typing with the field that requested
/// the draft, even when the client needs another frame to return it.
#[derive(Default)]
struct Opening {
    version: (String, String),
    edits: Vec<DraftEdit>,
    bytes: usize,
}

enum DraftEdit {
    Key(Key),
    Paste(String),
}

impl std::fmt::Debug for Opening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opening")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl Opening {
    /// [queue.first] Apply edits to the returned text in arrival order.
    /// Ctrl+U belongs to that text even before the first paste arrives.
    fn push(&mut self, edit: DraftEdit) -> Did {
        let cost = match &edit {
            DraftEdit::Key(_) => 1,
            DraftEdit::Paste(s) => s.len().max(1),
        };
        if self.bytes.saturating_add(cost) > vapor_core::typed_input::MAX_TYPED_BYTES {
            return Did::And(Then::Say(FULL.into()));
        }
        self.bytes += cost;
        self.edits.push(edit);
        Did::Done
    }

    fn apply(self, field: &mut Field, cx: &Cx) -> bool {
        let cx = Cx {
            rows: WRITTEN,
            ..under(cx)
        };
        for edit in self.edits {
            match edit {
                DraftEdit::Key(key) => {
                    field.key(key, &cx);
                }
                DraftEdit::Paste(text) => {
                    if !field.paste(&text) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn edit_key(key: Key) -> bool {
    matches!(
        key.code,
        Code::Erase | Code::Backspace | Code::Delete | Code::All | Code::Cut | Code::Undo
    ) || key.ctrl
        && matches!(
            key.code,
            Code::Char('u' | 'w' | 'h' | 'd' | 'k' | 'a' | 'e' | 'j' | 'x' | 'y' | 'z' | 'Z')
        )
        || key.alt && matches!(key.code, Code::Char('d' | 'b' | 'f'))
}

/// An item that was answered here.
#[derive(Debug)]
struct Sent {
    version: (String, String),
    from: String,
    until: Secs,
    /// It opens the window where the person goes on, and the item stays.
    opens: bool,
    /// A question that comes back before the reply can be answered again.
    given: Given,
    /// What stood in the field when the answer went out. Below a session, the question can come
    /// back before the reply, and then somebody writes on.
    words: String,
    /// The daemon has taken it.
    taken: bool,
    /// If the question disappears before the reply, keep the original field
    /// here. The outgoing text can also contain labels of ticked choices.
    field: Option<Field>,
}

impl Sent {
    fn awaits_text(&self) -> bool {
        !self.taken && self.given.written().is_some()
    }

    /// Whether these words went out as this answer.
    fn gave(&self, version: &(String, String), words: &str) -> bool {
        self.given.written().is_some() && self.version == *version && self.words == words
    }
}

/// What somebody wrote for a question that is gone.
#[derive(Debug)]
struct Left {
    /// The old title.
    from: String,
    field: Field,
    /// The version of the question. Below its session, it can come back.
    of: Option<(String, String)>,
}

impl Left {
    fn new(from: String, field: Field, of: (String, String)) -> Self {
        let of = Some(of);
        Self { from, field, of }
    }
}

/// What the person can do with an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Choice {
    /// Reads the request by itself. It has so many rows.
    ShowAll(usize),
    /// The question fits below a session, but its answers need more room.
    #[serde(alias = "ShowActions")]
    ShowAnswers,
    /// The answer at this place.
    Answer(usize),
    Compare,
    RequestInfo,
    /// An answer in their own words.
    Write,
    /// Sends the ticked answers or the draft next to Other.
    Send,
    Later,
    Open,
    Read,
}

impl Choice {
    /// Another width gives a request another number of rows.
    fn is(self, other: Self) -> bool {
        self == other || matches!((self, other), (Self::ShowAll(_), Self::ShowAll(_)))
    }
}

/// An item as it is on screen.
struct Shown<'a> {
    need: &'a Need,
    /// The rule below a client replaces exactly one title row.
    title_rows: usize,
    /// The rows of the request, and under them what its client says about it.
    text: Vec<Line>,
    /// The preview beside the queue shows the full request.
    beside: bool,
    /// The part of the request that scrolls between the title and the actions in Home.
    inline: Option<Pages>,
    choices: Vec<Choice>,
    /// The highlighted choice. An item that needs care has none until the person moves, and so
    /// has one that Vapor couldn't check.
    on: Option<usize>,
}

impl Shown<'_> {
    fn choice(&self) -> Option<Choice> {
        self.on.map(|on| self.choices[on])
    }

    /// Space left for the request after its title, explanation, and buttons.
    fn room(&self, answers: usize, home: &Home, cx: &Cx) -> usize {
        let title = open_title(self.need, home, cx, self.title_rows).len();
        usize::from(cx.rows).saturating_sub(title + held(self.need, cx).len() + answers)
    }
}

/// Names the rows of an item, here and in the preview. A request that changed has new ones.
pub fn key(need: &Need) -> String {
    format!("{} {}", need.id, need.seen)
}

/// Names the rows of a request at this width.
fn rows(need: &Need, cx: &Cx) -> String {
    format!("{} {}", key(need), cx.width)
}

/// Whether the rows with this name belong to the item. Each page of a long request has a name
/// of its own, which starts with the item's.
fn has(need: &Need, name: &str) -> bool {
    let rest = name.strip_prefix(need.id.as_str());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

pub(crate) fn is(need: &Need, version: &(String, String)) -> bool {
    (&need.id, &need.seen) == (&version.0, &version.1)
}

pub(crate) fn version(need: &Need) -> (String, String) {
    (need.id.clone(), need.seen.clone())
}

/// [queue.changed] A draft can have a newer version than the question.
pub(crate) fn review_version(need: &Need) -> (String, String) {
    (need.id.clone(), need.review_seen().to_owned())
}

fn draft(need: &Need) -> Option<&Answer> {
    let (Reply::One { answers } | Reply::Several { answers }) = &need.reply else {
        return None;
    };
    answers.last().filter(|answer| {
        need.seen.starts_with("question-") && answer.id == vapor_proto::home::EDIT_DRAFT
    })
}

/// Whether what somebody wrote stays when its question goes away. The words for a client's own
/// question go with it. Below the session they stay, because the rest of them would go to the
/// client or to the next question. Nothing there is ever saved.
fn keeps(below: bool, version: &(String, String)) -> bool {
    below || !version.1.starts_with("question-")
}

// [queue.unsure] A poll can end before the client renews it for the same question.
pub(crate) fn suspended_form(need: &Need) -> bool {
    need.kind == NeedKind::CheckSession
        && need.reply == Reply::Pane
        && need.seen.starts_with("question-")
}

/// Reports are prose. Keep permission prompts and questions verbatim,
/// including command lines, paths, and choice labels.
fn is_report(need: &Need) -> bool {
    !need.care && !need.unchecked && matches!(need.kind, NeedKind::MissionResult | NeedKind::Review)
}

// [missions.stop] A stopped report asks where to keep it. The manager
// uses a separate question for anything that needs a decision.
pub(crate) fn completed(need: &Need) -> bool {
    need.kind == NeedKind::MissionResult && !need.failed && !need.care && !need.unchecked
}

// [missions.stop] A short summary puts pending priorities on the first line.
// Linked missions can then come before a separate line of resolved findings.
fn same_counts(snapshot: &str, current: &str) -> bool {
    if snapshot == current {
        return true;
    }
    let mut lines = current.lines();
    let first = lines.next().unwrap_or_default();
    let (then, priorities) = snapshot.split_once(" · ").unwrap_or((snapshot, ""));
    let (now, pending) = first.split_once(" · ").unwrap_or((first, ""));
    // Older daemons also include the command for the full report.
    let outcomes = lines
        .take_while(|line| !line.starts_with("Details · vapor mission show "))
        .filter(|line| {
            !line.starts_with("Report ")
                && !line.starts_with("Owner ")
                && !line.starts_with("Sent to ")
                && !line.ends_with(" more linked missions")
        });
    priorities == pending
        && std::iter::once(now)
            .chain(outcomes)
            .flat_map(|line| line.split(", "))
            .eq(then.split(", "))
}

/// [missions.stop] The dated counts are useful when ownership has changed.
/// Compare all the counts. Leave the saved text and manager's words alone.
fn result_body(need: &Need) -> Option<&str> {
    use vapor_core::missions::stop::COMPLETION_TITLE;
    if !completed(need) {
        return None;
    }
    let (heading, body) = need.text.split_once('\n').unwrap_or((&need.text, ""));
    if heading != COMPLETION_TITLE {
        return None;
    }
    if let Some((line, report)) = body.split_once('\n')
        && let Some(then) = line.strip_prefix("Findings at completion · ")
        && let Some(current) = need
            .detail
            .as_deref()
            .and_then(|s| s.strip_prefix("Current findings · "))
        && same_counts(then, current)
    {
        return Some(report);
    }
    Some(body)
}

fn keep_or_archive(need: &Need) -> bool {
    use vapor_core::missions::stop::{ARCHIVE, KEEP_RESULT};
    let Reply::One { answers } = &need.reply else {
        return false;
    };
    completed(need)
        && matches!(answers.as_slice(), [archive, keep]
        if archive.label == ARCHIVE && keep.label == KEEP_RESULT && !archive.opens && !keep.opens)
}

fn request_rows(need: &Need, width: usize) -> Vec<Line> {
    if let Some(body) = result_body(need) {
        let mut lines = report(
            need,
            "No reply needed. Scheduled checks stopped.",
            width,
            Tone::Text,
        );
        lines.extend(report(need, body, width, Tone::Text));
        if keep_or_archive(need) {
            let help = "Archive closes the mission’s tabs. Keep in Missions clears this notice. Both keep the report. Neither starts work.";
            lines.extend(report(need, help, width, Tone::Dim));
        }
        return lines;
    }
    if is_report(need) {
        return report(need, &need.text, width, Tone::Text);
    }
    request(need, width)
        .into_iter()
        .map(|(text, join)| row(need, text).joined(join))
        .collect()
}

fn report(need: &Need, text: &str, width: usize, tone: Tone) -> Vec<Line> {
    markdown::lines_in(text, width, tone)
        .into_iter()
        .map(|line| Line {
            key: key(need),
            tap: Some(item(need)),
            asks: true,
            indent: INDENT,
            ..line
        })
        .collect()
}

fn details(need: &Need, width: usize, tone: Tone) -> Vec<Line> {
    let Some(text) = need.detail.as_deref() else {
        return Vec::new();
    };
    if is_report(need) {
        return report(need, text, width, tone);
    }
    flow(text, width, 0)
        .into_iter()
        .map(|(text, join)| row(need, Piece::new(tone, text)).joined(join))
        .collect()
}

/// All rows of a request. A long line of a command breaks before `&&`, `||`, and `|` first, and
/// goes on further in, so that nobody takes the rest of it for a line of its own.
fn request(need: &Need, width: usize) -> Vec<(Piece, Join)> {
    let mut rows = Vec::new();
    let asks = need.kind == NeedKind::Permission;
    for line in display_text(need).lines() {
        let line = line.replace('\t', "    ");
        let tone = if asks { changed(&line) } else { Tone::Text };
        let mut add = |text: &str, hang, first| {
            let parts = flow(text, width, hang).into_iter().enumerate();
            let parts = parts.map(|(n, (part, join))| (part, if n == 0 { first } else { join }));
            rows.extend(parts.map(|(part, join)| (Piece::new(tone, part), join)));
        };
        if !asks || line.width() <= width {
            add(&line, 0, Join::Line);
            continue;
        }
        let mut text = line.trim_start_matches(' ').to_owned();
        let own = (line.len() - text.len()).min(width / 2);
        for sign in ["&&", "||", "|"] {
            text = text.replace(&format!(" {sign} "), &format!("\n{sign} "));
        }
        for (n, part) in text.lines().enumerate() {
            let (own, join) = if n == 0 {
                (own, Join::Line)
            } else {
                (own + 4, Join::Space)
            };
            add(&format!("{:own$}{part}", ""), own + 4, join);
        }
    }
    rows
}

/// The tone for a line of an edit, which has its number before the sign. Without a number, the
/// sign can belong to an option of a command.
fn changed(line: &str) -> Tone {
    let line = line.trim_start();
    let text = line.trim_start_matches(|c: char| c.is_ascii_digit());
    match text.trim_start().chars().next() {
        Some('+') if text.len() < line.len() => Tone::Added,
        Some('-') if text.len() < line.len() => Tone::Removed,
        _ => Tone::Text,
    }
}

/// Only the compact strip below a session can substitute a button for the answers.
fn choices(need: &Need, long: Option<usize>, home: &Home, cx: &Cx) -> Vec<Choice> {
    let opens = need.session.is_some()
        || need
            .mission
            .as_deref()
            .is_some_and(|id| crate::missions::can_show(id, home, cx.now));
    let mut choices = match (long, &need.reply) {
        (Some(rows), _) => vec![Choice::ShowAll(rows)],
        (None, Reply::Pane) => opens.then_some(Choice::Open).into_iter().collect(),
        (None, Reply::Text) => vec![Choice::Write],
        (None, Reply::One { answers } | Reply::Several { answers }) => {
            let own = |id: &str| {
                (id == OTHER || draft(need).is_some_and(|a| a.id == id)).then_some(Choice::Write)
            };
            let answers = answers.iter().enumerate();
            answers
                .map(|(n, answer)| own(&answer.id).unwrap_or(Choice::Answer(n)))
                .collect()
        }
    };
    if long.is_none() && matches!(need.reply, Reply::Several { .. }) {
        choices.push(Choice::Send);
    }
    if matches!(
        need.kind,
        NeedKind::Question | NeedKind::CheckSession | NeedKind::Permission
    ) && let Some(session) = need.session.as_deref().and_then(|id| home.session(id))
        && crate::sessions::readable(session)
        && (need.reply == Reply::Pane || {
            let turn = tiles::turn(session, home.recent(&session.id));
            tiles::last_words(turn).is_some_and(|m| beyond_preview(&m.text))
        })
    {
        choices.push(Choice::Read);
    }
    let opens = opens && !choices.contains(&Choice::Open);
    if !completed(need) || home.needs.len() > 1 || choices.is_empty() {
        choices.push(Choice::Later);
    }
    choices.extend(opens.then_some(Choice::Open));
    choices
}

/// Whether this is one of several answers that go together. Others answer alone.
fn ticks(need: &Need, answer: usize) -> bool {
    matches!(&need.reply, Reply::Several { answers }
        if answers.get(answer).is_some_and(|a| a.id.parse::<usize>().is_ok()))
}

/// Names the item's version too, so that a tap never answers words that were not there.
fn target(choice: Choice, need: &Need) -> String {
    format!("{choice:?} {}", key(need))
}

/// Whether this answer opens the window where the person goes on.
fn opens(need: &Need, given: &Given) -> bool {
    matches!((&need.reply, given), (Reply::One { answers }, Given::One(id))
        if answers.iter().any(|answer| answer.opens && answer.id == *id))
}

fn answers(need: &Need) -> &[Answer] {
    match &need.reply {
        Reply::One { answers } | Reply::Several { answers } => answers,
        Reply::Text | Reply::Pane => &[],
    }
}

/// Only a fixed menu can express a permission. The reader preserves every
/// source character and uses no Markdown on this route. A request whose
/// text can hide or reorder the command needs the original pane.
#[cfg(feature = "desktop")]
fn permission_form(need: &Need) -> Option<vapor_core::presentation::AnswerForm> {
    use vapor_core::presentation::{AnswerForm, permission_menu};
    let Reply::One { answers } = &need.reply else {
        return None;
    };
    if need.from.trim().is_empty() || !permission_menu(answers) {
        return None;
    }
    let fields = [
        Some(need.from.as_str()),
        Some(need.text.as_str()),
        need.detail.as_deref(),
    ];
    let mut room = 64 * 1024usize;
    for field in fields
        .into_iter()
        .flatten()
        .chain(answers.iter().filter_map(|a| a.covers.as_deref()))
    {
        room = room.checked_sub(field.len())?;
        // Apply the same test as the command approval reader to the
        // sender, request, details and every future scope. Some printable
        // characters have no glyph when the whole field consists of them.
        if vapor_core::approval::has_hidden_text(field)
            || field.chars().any(|ch| {
                ch != '\n' && (ch == '\u{2800}' || vapor_core::typed_input::refusal(ch).is_some())
            })
            || !field.chars().any(|ch| {
                !ch.is_whitespace()
                    && unicode_width::UnicodeWidthChar::width(ch).is_some_and(|w| w > 0)
            })
        {
            return None;
        }
    }
    Some(AnswerForm {
        choices: answers.len(),
        multiple: false,
        writable: false,
    })
}

/// Free-form answers belong only to ordinary questions. Opening another
/// app or resuming a client's own field stays on its original route.
#[cfg(feature = "desktop")]
pub(crate) fn desktop_form(need: &Need) -> Option<vapor_core::presentation::AnswerForm> {
    use vapor_core::presentation::AnswerForm;
    if need.held.is_some()
        || need.failed
        || need.decision.is_some()
        || need.id.is_empty()
        || need.seen.is_empty()
        || need.text.trim().is_empty()
        || need.text.len() + need.detail.as_deref().unwrap_or_default().len() > 64 * 1024
    {
        return None;
    }
    if need.kind == NeedKind::Permission {
        return permission_form(need);
    }
    if need.kind != NeedKind::Question || need.care || need.unchecked {
        return None;
    }
    if need.reply == Reply::Text {
        return Some(AnswerForm {
            choices: 0,
            multiple: false,
            writable: true,
        });
    }
    let choices = answers(need);
    let multiple = matches!(need.reply, Reply::Several { .. });
    let writable = choices.last().is_some_and(|a| a.id == OTHER);
    let count = choices.len() - usize::from(writable);
    if !(1..=16).contains(&count) {
        return None;
    }
    for (i, a) in choices.iter().enumerate() {
        if a.label.trim().is_empty()
            || a.label.len() > 4096
            || a.id.is_empty()
            || a.covers.is_some()
            || a.opens
            || a.id == vapor_proto::home::EDIT_DRAFT
            || question_control(&need.seen, &a.id)
            || a.label.chars().any(char::is_control)
            || choices[..i]
                .iter()
                .any(|b| b.label.trim() == a.label.trim() || b.id == a.id)
            || (i < count && (a.id == OTHER || (multiple && a.id != i.to_string())))
        {
            return None;
        }
    }
    Some(AnswerForm {
        choices: count,
        multiple,
        writable,
    })
}

/// The native review shows the same combined answer as the terminal.
/// Only the delivery step separates the option indices from the text.
fn written_answer(need: &Need, ticked: &[usize], own: &str) -> Given {
    let mut said: Vec<_> = ticked.iter().map(|n| words(need, *n)).collect();
    said.push(own);
    Given::Text(said.join("\n"))
}

#[cfg(feature = "desktop")]
pub(crate) fn desktop_given(
    need: &Need,
    choice: vapor_core::presentation::AnswerState,
    own: &str,
) -> Option<Given> {
    use vapor_core::presentation::AnswerStage;
    let form = desktop_form(need)?;
    let selected: Vec<_> = (0..form.choices)
        .filter(|i| choice.selected & (1 << i) != 0)
        .collect();
    if selected.len() != choice.selected.count_ones() as usize {
        return None;
    }
    match choice.stage {
        AnswerStage::Preview
            if form.writable
                && !own.trim().is_empty()
                && (form.multiple || selected.is_empty()) =>
        {
            Some(written_answer(need, &selected, own.trim()))
        }
        AnswerStage::Select if form.multiple && !selected.is_empty() => Some(Given::Several(
            selected.iter().map(usize::to_string).collect(),
        )),
        AnswerStage::Select if !form.multiple && selected.len() == 1 => {
            Some(Given::One(answers(need)[selected[0]].id.clone()))
        }
        _ => None,
    }
}

/// What the answer at this place says.
fn words(need: &Need, answer: usize) -> &str {
    &answers(need)[answer].label
}

fn line_count(rows: usize) -> String {
    if rows == 1 {
        "1 line".to_owned()
    } else {
        format!("{rows} lines")
    }
}

fn label(choice: Choice, need: &Need, ticked: &[usize]) -> String {
    let word = match choice {
        Choice::Answer(n) => {
            let tick = match ticks(need, n) {
                true if ticked.contains(&n) => "✓ ",
                true => "· ",
                false => "",
            };
            return format!("{tick}{}", words(need, n));
        }
        Choice::ShowAll(rows) => return format!("Show all ({})", line_count(rows)),
        Choice::ShowAnswers if need.reply == Reply::Text => "Answer",
        Choice::ShowAnswers => "Show answers",
        Choice::Compare => "Compare",
        Choice::RequestInfo => "Request info",
        Choice::Write => draft(need).map_or("Other…", |a| a.label.as_str()),
        Choice::Send => "Send",
        Choice::Later => "Later",
        Choice::Open if need.session.is_none() => "Open mission",
        Choice::Open => "Open",
        Choice::Read => "Read message",
    };
    word.into()
}

fn pill(choice: Choice, need: &Need, words: &str, on: bool) -> Piece {
    // A request may have no default. Keep the answers distinct from secondary actions.
    let tone = match choice {
        _ if on => Tone::On,
        Choice::Answer(_) | Choice::Write | Choice::Send => Tone::Title,
        _ => Tone::Dim,
    };
    Piece::tap(tone, format!(" {words} "), target(choice, need))
}

/// A phone has blank rows for a thumb. A column of a wide pane can be as narrow.
fn thumbs(cx: &Cx) -> bool {
    // Leave room for the editor before padding the answers on a phone.
    cx.narrow() && cx.room.is_none() && cx.rows >= LOW + WRITTEN
}

/// The cells under a title.
fn under(cx: &Cx) -> Cx {
    Cx {
        width: cx.width.saturating_sub(INDENT),
        ..*cx
    }
}

/// The same for the preview. It is in a wide pane, whatever its own width is.
fn beside(width: u16, rows: u16, cx: &Cx) -> Cx {
    under(&Cx {
        width,
        rows,
        room: Some(rows),
        ..*cx
    })
}

/// The choices in rows. Many stand closer together when that saves a row.
fn pills(
    need: &Need,
    choices: &[Choice],
    on: Option<usize>,
    ticked: &[usize],
    cx: &Cx,
) -> Vec<Line> {
    let apart = |gap| spread(need, choices, on, ticked, gap, cx);
    let (rows, closer) = (apart("  "), apart(" "));
    if closer.len() < rows.len() {
        closer
    } else {
        rows
    }
}

/// The choices, with this gap between them. On a phone, a blank row above each row leaves room
/// for the thumb. An answer is never cut, and one that takes several rows has them to itself.
fn spread(
    need: &Need,
    choices: &[Choice],
    on: Option<usize>,
    ticked: &[usize],
    gap: &str,
    cx: &Cx,
) -> Vec<Line> {
    // The space before the first word and the one after the last stand in the margins.
    let width = usize::from(cx.width) + 2;
    let numbered = decision::allowed(need);
    let (mut rows, mut row, mut used) = (Vec::new(), Line::default(), 0);
    for (n, choice) in choices.iter().copied().enumerate() {
        if choice == Choice::Write && need.reply == Reply::Text {
            continue;
        }
        let parts = match choice {
            Choice::Answer(i) if numbered => decision::answer_rows(i, words(need, i), width - 2),
            _ => wrap(&label(choice, need, ticked), width - 2, 2),
        };
        for (part, words) in parts.iter().enumerate() {
            let pill = pill(choice, need, words, on == Some(n));
            if used > 0 && (parts.len() > 1 || used + gap.len() + pill.width() > width) {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            if thumbs(cx) && used == 0 && part == 0 {
                rows.push(Line::blank());
            }
            if used > 0 {
                row.left.push(Piece::new(Tone::Text, gap));
                used += gap.len();
            }
            used += pill.width();
            if parts.len() > 1 {
                used = width;
            }
            row.left.push(pill);
        }
    }
    rows.push(row);
    rows
}

/// Puts an empty field on the row of the other choices. It gets rows of its own once there is
/// something in it.
fn hint(rows: &mut Vec<Line>, need: &Need, width: u16) {
    let hint = Piece::tap(Tone::Dim, format!("{HINT} "), target(Choice::Write, need));
    let gap = Piece::new(Tone::Text, "  ");
    let used = rows[0].left.iter().map(Piece::width).sum::<usize>();
    if hint.width() + gap.width() + used <= usize::from(width) {
        rows[0].left.splice(0..0, [hint, gap]);
    } else {
        rows.insert(0, Line::new("", vec![hint]));
    }
}

/// Keep the title and compact answers in view without crowding out the request.
/// An unusually large set of choices scrolls with the text. Top returns to them.
fn pin_answers(rows: usize, cx: &Cx) -> bool {
    rows + 3 <= usize::from(cx.rows)
}

/// Keep two rows of context on either side of the keyboard highlight when they fit.
fn page(answers: usize, cx: &Cx) -> usize {
    let pinned = if pin_answers(answers, cx) { answers } else { 0 };
    let room = usize::from(cx.rows).saturating_sub(1 + pinned);
    if room >= 10 { room - 4 } else { room.max(1) }
}

fn reading(cx: &Cx) -> Cx {
    Cx {
        room: Some(cx.rows),
        ..*cx
    }
}

/// What an item is. Each sign says one thing, and its session has the same one.
pub(crate) fn sign(need: &Need) -> Piece {
    let (tone, sign) = match need.kind {
        _ if need.failed => (Tone::NeedsYou, "✗"),
        NeedKind::Permission if need.care => (Tone::NeedsYou, "!"),
        NeedKind::Permission => (Tone::Caution, "!"),
        NeedKind::Question if need.waiting_for_info() => (Tone::Dim, "…"),
        NeedKind::Question => (Tone::Text, "?"),
        NeedKind::CheckSession => (Tone::Caution, "▣"),
        NeedKind::SignIn => (Tone::Text, "◇"),
        NeedKind::Usage => (Tone::Text, "%"),
        NeedKind::Review if need.mission.is_some() => (Tone::Text, "•"),
        NeedKind::MissionResult => (Tone::Text, "○"),
        NeedKind::Review => (Tone::Good, "✓"),
    };
    Piece::new(tone, sign)
}

/// Whether an agent waits for the answer. Finished work and an empty login are in the queue as
/// well, and can come first there.
pub(crate) const fn stops(need: &Need) -> bool {
    need.kind.waits_for_person() && !need.waiting_for_info()
}

/// Browser steps share the sign-in wire kind with older screens.
/// The session's open action distinguishes them, even if its label changes.
fn browser(need: &Need) -> bool {
    need.kind == NeedKind::SignIn
        && need.session.is_some()
        && matches!(&need.reply, Reply::One { answers }
            if answers.iter().any(|answer| answer.opens && answer.id == "open"))
}

/// A login has no reply field. Passing its input on to the prompt
/// could save a sign-in code in a draft or send it to a session.
pub(crate) fn sign_in(need: &Need) -> bool {
    need.kind == NeedKind::SignIn
        && need.session.is_none()
        && answers(need).iter().any(|answer| answer.opens)
}

/// The same for the foot, which has more room.
pub(crate) fn called(need: &Need) -> &'static str {
    match need.kind {
        NeedKind::MissionResult if need.failed => "Mission failed",
        NeedKind::MissionResult => "Mission result",
        _ if need.failed => "Problem",
        NeedKind::Permission if need.care => "High-risk permission",
        NeedKind::Permission => "Permission",
        NeedKind::Question if need.waiting_for_info() => "Waiting for info",
        NeedKind::Question if need.decision.is_some() => "Decision",
        NeedKind::Question => "Question",
        NeedKind::CheckSession => "Session prompt",
        NeedKind::SignIn if browser(need) => "Browser",
        NeedKind::SignIn => "Sign-in",
        NeedKind::Usage => "Usage",
        NeedKind::Review => "To look at",
    }
}

/// How many of each kind there are, such as `1 permission · 2 questions`. After this many
/// kinds, the others count together, such as `3 more`.
fn kinds(items: &[&Need], short: bool, most: usize) -> String {
    let all = [
        (NeedKind::Permission, false, "permission", "perm"),
        (NeedKind::Question, false, "question", "ask"),
        (NeedKind::CheckSession, false, "prompt", "prompt"),
        (NeedKind::SignIn, false, "sign-in", "sign-in"),
        (NeedKind::SignIn, true, "browser step", "step"),
        (NeedKind::Usage, false, "usage", "usage"),
        (NeedKind::MissionResult, false, "result", "result"),
        (NeedKind::Review, false, "to look at", "to look at"),
    ];
    let mut rest = items.len();
    let counts = all.into_iter().filter_map(|(kind, step, full, brief)| {
        let count = items
            .iter()
            .filter(|need| {
                let shown = if need.waiting_for_info() {
                    NeedKind::Review
                } else {
                    need.kind
                };
                shown == kind && browser(need) == step
            })
            .count();
        let word = if short { brief } else { full };
        let many = count > 1 && !matches!(kind, NeedKind::Usage | NeedKind::Review);
        (count > 0).then(|| {
            (
                count,
                format!("{count} {word}{}", if many { "s" } else { "" }),
            )
        })
    });
    let counts = counts.take(most).map(|(count, words)| {
        rest -= count;
        words
    });
    let mut words: Vec<_> = counts.collect();
    if rest > 0 {
        words.push(format!("{rest} more"));
    }
    words.join(" · ")
}

fn login<'a>(need: &Need, home: &'a Home) -> Option<&'a Login> {
    let session = home.session(need.session.as_ref()?)?;
    let mut logins = home.usage.logins.iter();
    logins.find(|login| session.login.as_ref() == Some(&login.id))
}

fn report_with_findings(need: &Need) -> bool {
    completed(need) && need.detail.is_some()
}

/// Who asks, for the right end of a row. What Vapor itself asks about a login has no client.
fn who(need: &Need, home: &Home, cx: &Cx) -> [Token; 2] {
    // [missions.chat] Keep the age of the report when its chat had a later turn.
    let idle = if completed(need)
        && let Some(id) = need.mission.as_deref()
        && let Some(mission) = home.missions.iter().find(|m| m.id == id)
        && let Some(chat) = mission.chat.as_deref().and_then(|id| home.session(id))
        && chat.updated > need.since
        && chat.section() == SessionSection::Idle
    {
        Some(Token::new(Tone::Dim, "Chat idle").or(1, ""))
    } else {
        None
    };
    // [missions.stop] The explanation in the saved report can be below
    // the fold when ownership has changed since the report.
    if completed(need) && (idle.is_none() || need.detail.is_some()) {
        return [
            Token::new(Tone::Dim, BRIEF_COMPLETE)
                .or(2, "complete")
                .or(3, ""),
            idle.unwrap_or_else(Token::none),
        ];
    }
    if let Some(idle) = idle {
        return [idle, Token::none()];
    }
    let account = |client| tiles::account(client, login(need, home), cx);
    let nobody = || [Token::none(), Token::none()];
    need.client.map_or_else(nobody, account)
}

/// How long an item has waited, or when its asker stops waiting. The cells are those of the
/// longest form, so that no row changes while the person reads.
fn wait(need: &Need, now: Secs) -> (Piece, usize) {
    let Some(left) = need.until.map(|until| until.saturating_sub(now)) else {
        return (Piece::new(Tone::Dim, age(now, need.since)), 3);
    };
    let (tone, left) = remaining(left);
    (Piece::new(tone, format!("ends in {left}")), 14)
}

fn remaining(left: Secs) -> (Tone, String) {
    let tone = if left < LAST { Tone::Soon } else { Tone::Dim };
    let left = match left {
        0..60 => format!("{left} s"),
        60..3600 => format!("{} min", left / 60),
        _ => format!("{} h", left / 3600),
    };
    (tone, left)
}

/// The first row of an item: its sign, these words, and at the right who asks and for how long.
fn title(need: &Need, words: Vec<Token>, who: [Token; 2], cx: &Cx) -> Line {
    let (wait, most) = wait(need, cx.now);
    let spare = most.saturating_sub(wait.width());
    let width = usize::from(cx.width + INDENT).saturating_sub(spare);
    let left = std::iter::once(Token::of(sign(need))).chain(words);
    let right = who.into_iter().chain([Token::of(wait)]);
    Line {
        key: key(need),
        tap: Some(item(need)),
        ..fit::line(left.collect(), right.collect(), width as u16)
    }
}

/// The cells that a title keeps while other words give way. The sign, the wait, and the space
/// around them are always there.
fn least(need: &Need, cx: &Cx) -> usize {
    let room = usize::from(cx.width + INDENT).saturating_sub(wait(need, cx.now).1 + 4);
    let room = if report_with_findings(need) {
        // Reserve the verdict and its separator before wrapping the title.
        // On smaller screens the shorter verdict gives way first.
        room.saturating_sub(BRIEF_COMPLETE.width() + 3)
            .max(12)
            .min(room)
    } else {
        room
    };
    need.from.width().min(TITLE).min(room)
}

/// The title of the open item, in one row or two. The preview has all of a long one.
fn open_title(need: &Need, home: &Home, cx: &Cx, most: usize) -> Vec<Line> {
    let words = Token::title(Tone::Title, &need.from, least(need, cx)).gap(" ");
    let mut lines = vec![Line {
        asks: true,
        ..title(need, vec![words], who(need, home, cx), cx)
    }];
    let cut = lines[0].left.iter_mut().find_map(|piece| match piece {
        Piece::Text { text, tone, .. } if *tone == Tone::Title => Some(text),
        _ => None,
    });
    let cut = cut.filter(|text| text.width() < need.from.width());
    if let Some(first) = cut.filter(|_| most > 1 && cx.beside.is_none())
        && let Some(mut begin) = wrap(&need.from, first.width(), 0).into_iter().next()
        && let Some(rest) = need.from.strip_prefix(&*begin)
    {
        // [queue.first] The line break separates the worker, mission, or task.
        let mut rest = rest.trim_start();
        if need.session.is_some() && need.mission.is_some() {
            if let Some(heading) = begin.strip_suffix(" ·") {
                begin.truncate(heading.len());
            } else {
                rest = rest.strip_prefix("· ").unwrap_or(rest);
            }
        }
        if let Some(rest) = tiles::start(rest, cx.width.into(), 1).pop() {
            *first = begin;
            lines.push(row(need, Piece::new(Tone::Title, rest)));
        }
    }
    lines
}

/// An item that isn't open: its title, and its first words where there is room.
fn peek(need: &Need, home: &Home, cx: &Cx) -> Line {
    let report = is_report(need).then(|| tiles::plain(result_body(need).unwrap_or(&need.text)));
    let first = report
        .as_deref()
        .unwrap_or(&need.text)
        .lines()
        .next()
        .unwrap_or_default();
    // A sentence about a login begins with its name, which stands there already.
    let rest = first.strip_prefix(&*need.from);
    let rest = rest.filter(|rest| need.session.is_none() && rest.starts_with(' '));
    let first = rest.map_or(first, str::trim_start);
    let words = vec![
        Token::title(Tone::Text, &need.from, least(need, cx)).gap(" "),
        Token::title(Tone::Dim, first, first.width().min(8)).or(1, ""),
    ];
    title(need, words, who(need, home, cx), cx)
}

/// A row of what an item says.
fn row(need: &Need, text: Piece) -> Line {
    Line {
        tap: Some(item(need)),
        asks: true,
        indent: INDENT,
        ..Line::new(key(need), vec![text])
    }
}

/// Only an inline request can use spare rows. Reader pages have no row taps,
/// and a count in place of the third row points to the side preview.
pub(crate) fn can_grow(lines: &[Line]) -> bool {
    lines
        .iter()
        .filter(|line| line.asks && line.tap.is_some() && !line.more)
        .nth(START)
        .is_some()
}

/// Why Vapor left it to the person.
fn held(need: &Need, cx: &Cx) -> Vec<Line> {
    let why = need.held.iter();
    let why = why.flat_map(|why| flow(&format!("held: {why}"), cx.width.into(), 2));
    why.map(|(why, join)| row(need, Piece::new(Tone::Caution, why)).joined(join))
        .collect()
}

/// The cells for a title in the heading above a preview of this width, however long the wait
/// gets.
fn headroom(need: &Need, width: u16, now: Secs) -> usize {
    usize::from(Head::room(width)).saturating_sub(wait(need, now).1 + 2)
}

/// An item in the preview: everything that stands between its heading and its answers, what
/// happened before it, and whether the answers fit under all of it.
fn whole<'a>(need: &Need, home: &'a Home, cx: &Cx) -> (Vec<Line>, &'a [Moment], bool) {
    let width = usize::from(cx.width);
    let mut lines = Vec::new();
    // The queue and the heading cut a long title, so here is the place to read it.
    if need.from.width() > headroom(need, cx.width + INDENT, cx.now) {
        let names = flow(&need.from, width, 0).into_iter();
        lines.extend(
            names.map(|(name, join)| row(need, Piece::new(Tone::Title, name)).joined(join)),
        );
    }
    let mut past: &[Moment] = &[];
    let session = need.session.as_ref().and_then(|id| home.session(id));
    if let Some(session) = session {
        lines.extend(tiles::facts(session, home, cx, width));
        past = tiles::turn(session, home.recent(&session.id));
    }
    if !lines.is_empty() {
        lines.push(Line::blank());
    }
    let mut why = details(need, width, Tone::Text);
    if !why.is_empty() {
        why.push(Line::blank());
    }
    // Two cells stay free at the right end of the ground.
    let inset = Cx {
        width: cx.width.saturating_sub(2),
        ..*cx
    };
    let mut request = request_rows(need, inset.width.into());
    let held = held(need, &inset);
    let answers = pills(need, &choices(need, None, home, cx), None, &[], cx);
    // Two edges around the request and one blank before its buttons.
    let used = lines.len() + why.len() + held.len() + request.len() + answers.len() + 3;
    let fits = used <= usize::from(cx.rows);
    if !fits && display_text(need) != need.text {
        // The side preview has no answer buttons at this height. Keep
        // the client's printed menu in the scrollable question instead.
        request = flow(&need.text, inset.width.into(), 0)
            .into_iter()
            .map(|(text, join)| row(need, Piece::new(Tone::Text, text)).joined(join))
            .collect();
    }
    let edge = || std::iter::once(Line::blank());
    let request = edge().chain(held).chain(request).chain(edge());
    let ground = if completed(need) {
        Ground::Soft
    } else {
        Ground::Alarm
    };
    lines.extend(why);
    lines.extend(request.map(|line| Line { ground, ..line }));
    lines.push(Line::blank());
    (lines, past, fits)
}

pub(crate) fn beyond_preview(text: &str) -> bool {
    text.len() > Recent::PREVIEW && text.chars().nth(Recent::PREVIEW).is_some()
}

/// [queue.unsure] A client can report a dialog or a question without its text.
fn missing_prompt(need: &Need) -> bool {
    matches!(need.kind, NeedKind::Question | NeedKind::CheckSession)
        && need.session.is_some()
        && need.reply == Reply::Pane
        && !need.seen.starts_with("permission-")
        && need.detail.is_none()
        && matches!(
            need.text.as_str(),
            vapor_proto::CLIENT_DIALOG | vapor_proto::CLIENT_QUESTION
        )
}

/// [queue.unsure] Only a dialog without a prompt can use a hint from the
/// transcript. Keep code fences and indentation until the check is done.
pub(crate) fn message<'a>(need: &Need, moment: &'a Moment) -> Vec<(&'static str, &'a str)> {
    let text = moment.text.trim_end();
    let mut parts = Vec::new();
    if text.is_empty()
        || text.trim_start() == need.text.trim()
        || need.detail.as_deref() == Some(text)
    {
        return parts;
    }
    let body = if missing_prompt(need)
        && let Some(ask) = vapor_core::question::possible(text)
    {
        parts.push(("Possible question", ask));
        // An identical quotation later in the message belongs to the quote.
        match text.rsplit_once('\n') {
            Some((before, last)) if std::ptr::eq(last.trim(), ask) => before.trim_end(),
            None => "",
            _ => text,
        }
    } else {
        text
    };
    if !body.is_empty() {
        let label = if moment.kind == MomentKind::Update {
            "Latest update"
        } else {
            "Latest message"
        };
        parts.push((label, body));
    }
    parts
}

/// Context can arrive after the request. It scrolls below the answers.
fn context(need: &Need, moment: &Moment, width: usize, read: bool) -> Vec<Line> {
    let parts = if beyond_preview(&moment.text) {
        let how = if read {
            "Choose Read message for the full text."
        } else {
            "Open the session for the full text."
        };
        vec![("Latest message", how)]
    } else {
        message(need, moment)
    };
    let mut lines = Vec::new();
    for (label, text) in parts {
        lines.push(Line::blank());
        lines.extend(
            Line::flow("", Tone::Name, label, width)
                .into_iter()
                .chain(markdown::lines(text, width))
                .map(|line| Line { indent: 2, ..line }),
        );
    }
    lines
}

pub(crate) fn item(need: &Need) -> Tap {
    Tap(format!("item {}", need.id))
}

/// The heading above the items after the open one, and the keys of the open one.
fn next(count: usize, keys: &str, cx: &Cx) -> Line {
    let words = [String::from("Up next"), count.to_string()];
    let words = words.map(|word| Token::new(Tone::Name, word));
    let keys = Token::new(Tone::Dim, keys).or(1, "");
    Line {
        form: Form::Rule,
        key: "next".into(),
        ..fit::line(words.into(), vec![keys], Head::room(cx.width + INDENT))
    }
}

fn ask(request: HomeRequest) -> Did {
    Did::And(Then::Ask(request))
}

impl Queue {
    /// The same queue with a voice, which nothing else may use. `motion` is off for somebody who
    /// wants a screen that keeps still.
    #[must_use]
    pub fn with_voice(self, voice: Voice, motion: bool) -> Self {
        Self {
            voice: Dictation::new(voice, motion),
            ..self
        }
    }

    /// Whether what somebody says goes into the answer to this item.
    fn hears(&self, need: &Need) -> bool {
        self.spoken.as_ref().is_some_and(|spoken| is(need, spoken))
    }

    /// The place of the item when this is "Send" for an answer whose last words haven't come
    /// yet, or whose failure nobody has seen. It waits for them, as Enter does. It says nothing
    /// about a download.
    fn sends_spoken(&self, tap: &Tap, home: &Home, cx: &Cx) -> Option<usize> {
        let send = |need: &&Need| self.hears(need) && tap.0 == target(Choice::Send, need);
        let items = self.items(home, &under(cx));
        items.iter().position(send).filter(|_| !self.asks())
    }

    /// Ends the recording, because the person goes on in another way. The words stay.
    fn stop(&mut self) {
        let spoken = self.spoken.as_ref();
        if let Some(field) = spoken.and_then(|spoken| self.written.get_mut(spoken)) {
            self.voice.stop(field);
        }
    }

    /// Takes in what was said since the last look. After an Enter, the answer goes out with it,
    /// unless its item has changed or gone away. True when the highlight has moved on.
    fn hear(&mut self, home: &Home, cx: &Cx) -> bool {
        let Some(spoken) = self.spoken.clone() else {
            return false;
        };
        // An item that goes away takes its field with it.
        let mut gone = Field::default();
        let field = self.written.get_mut(&spoken).unwrap_or(&mut gone);
        let Some(end) = self.voice.hear(field) else {
            return false;
        };
        self.spoken = None;
        match end {
            End::Over => {}
            End::Failed(why) => (self.unheard, self.misheard) = (Some(why), true),
            End::Full(_) => (self.unheard, self.misheard) = (Some(FULL.into()), true),
            End::Send(_) => {
                let at = self.at.clone();
                let mut items = self.items(home, cx).into_iter();
                let did = items.find(|need| is(need, &spoken)).map(|need| {
                    let shown = self.shown(need, home, cx);
                    self.write(&shown, false, home, cx)
                });
                match did {
                    Some(Did::And(Then::Ask(request))) => self.wish = Some(request),
                    Some(Did::And(Then::Say(why))) => self.unheard = Some(why),
                    _ => {}
                }
                return self.at != at;
            }
        }
        false
    }

    /// Before a live form returns, the draft can take more words but cannot go out.
    fn waiting(&self, home: &Home) -> Option<&(String, String)> {
        self.at.as_ref().filter(|at| {
            self.writing
                && (home.needs.is_empty()
                    || home.needs.iter().any(|n| is(n, at) && suspended_form(n)))
        })
    }

    fn waiting_field(&mut self, home: &Home) -> Option<&mut Field> {
        let at = self.waiting(home)?.clone();
        Some(self.written.entry(at).or_default())
    }

    /// A late refusal waits its turn behind the field that has the cursor, and below a session
    /// behind the question that stands there.
    fn finished(&self) -> Option<&Left> {
        let front = self.finished.front();
        front.filter(|_| !self.writing && !self.behind)
    }

    fn finished_field(&mut self) -> Option<&mut Field> {
        self.finished()?;
        self.finished.front_mut().map(|left| &mut left.field)
    }

    /// The empty rows under "All clear", while it stands.
    fn clear(&self, cx: &Cx) -> Option<usize> {
        let (until, rows) = self.clear?;
        // The clock of the machine can be set back.
        (cx.now < until && cx.now + CLEAR >= until).then_some(rows)
    }

    /// Whether the daemon has an answer to this item that `opens` a window, or one that doesn't.
    fn is_sent(&self, need: &Need, opens: bool, cx: &Cx) -> bool {
        let mut sent = self.sent.iter();
        sent.any(|s| s.opens == opens && is(need, &s.version) && cx.now < s.until)
    }

    fn items<'a>(&self, home: &'a Home, cx: &Cx) -> Vec<&'a Need> {
        let opening = self.revealing(cx);
        let hidden = |need: &Need| {
            self.is_sent(need, false, cx) || opening.is_some_and(|r| r.replaces(need))
        };
        let mut items: Vec<_> = home.needs.iter().filter(|need| !hidden(need)).collect();
        // Those that nobody put off have no place there, and that comes first.
        items.sort_by_key(|need| self.later.iter().position(|v| is(need, v)));
        items
    }

    fn expanded_question(&self, items: &[&Need]) -> Option<usize> {
        let version = self.expanded.as_ref()?;
        items
            .iter()
            .position(|n| is(n, version) && !self.decisions.waiting(n))
    }

    /// The keyboard selection takes precedence over a question being read.
    fn current(&self, items: &[&Need]) -> usize {
        self.at
            .as_ref()
            .and_then(|(id, _)| items.iter().position(|need| need.id == *id))
            .or_else(|| self.expanded_question(items))
            .unwrap_or_else(|| self.index.min(items.len().saturating_sub(1)))
    }

    fn is_at(&self, need: &Need) -> bool {
        self.at.as_ref().is_some_and(|at| is(need, at))
    }

    /// Moves the highlight to the item at this place.
    fn stand(&mut self, index: usize, home: &Home, cx: &Cx) {
        self.decisions.close();
        self.expanded = None;
        let items = self.items(home, cx);
        self.index = index.min(items.len().saturating_sub(1));
        let item = items.get(self.index);
        self.at = item.map(|need| version(need));
        // Leaving the preview can restore a session row before the
        // neighbor. Advance from its place in the restored list.
        if self.revealing.take().is_some() && items.len() < home.needs.len() {
            self.index = self.current(&self.items(home, cx));
        }
        self.reading = None;
        self.from = item.map_or_else(String::new, |need| need.from.clone());
        self.writing = item.is_some_and(|need| need.reply == Reply::Text);
        self.open &= item.is_some();
        (self.on, self.page, self.unheard) = (None, None, None);
        self.voice.clear_microphone_denied();
    }

    // [queue.changed] A timeout or refusal can precede the first
    // update that removes a preview. The person has not chosen a
    // default on its replacement, even if the whole list changed.
    fn replace_selection(&mut self, index: usize, home: &Home, cx: &Cx) {
        let neutral = self.at.is_some() && self.at == self.neutral;
        self.stand(index, home, cx);
        if neutral {
            self.neutral = self.at.clone();
        }
        self.writing = false;
    }

    fn ticks(&self, need: &Need) -> &[usize] {
        self.ticked
            .get(&version(need))
            .filter(|picks| picks.iter().all(|&n| ticks(need, n)))
            .map_or(&[], Vec::as_slice)
    }

    fn below_rows(&self) -> usize {
        START + 1 + self.spare
    }

    fn inline_page(&self, need: &Need, cx: &Cx, total: usize, room: usize) -> Option<Pages> {
        let room = room.min(SHORT + self.spare);
        if total <= room {
            return None;
        }
        // A single row of controls replaces the last line only when the text overflows.
        let visible = room.saturating_sub(1).max(1);
        let first = self
            .scroll
            .as_ref()
            .filter(|(name, _)| *name == rows(need, cx))
            .map_or(0, |(_, at)| *at);
        Pages::new(total, visible, first)
    }

    fn shown<'a>(&self, need: &'a Need, home: &Home, cx: &Cx) -> Shown<'a> {
        let width = usize::from(cx.width);
        let about = details(need, width, Tone::Dim).into_iter();
        let request = request_rows(need, width);
        let text = if report_with_findings(need) {
            about.chain(request).collect()
        } else {
            request.into_iter().chain(about).collect()
        };
        let mut shown = Shown {
            need,
            title_rows: if self.below { 1 } else { 2 },
            text,
            beside: false,
            inline: None,
            choices: choices(need, None, home, cx),
            on: None,
        };
        let status = self.question_status(need, cx);
        let opening = matches!(status, Some(QuestionStatus::Opening));
        if let Some(status) = status {
            if opening {
                shown.choices.retain(|c| !matches!(c, Choice::Answer(_)));
            }
            let tone = if opening { Tone::Dim } else { Tone::Caution };
            shown.text.push(row(need, Piece::new(tone, status.text())));
        }
        self.decisions.decorate(&mut shown, self.below, cx);
        let mut resume = draft(need).is_some();
        // Keep Other as the way back into the editor. A second tap on
        // that same button must never submit the draft.
        if !self.below
            && matches!(need.reply, Reply::One { .. })
            && let Some(i) = shown.choices.iter().position(|c| *c == Choice::Write)
            && let Some(field) = self.written.get(&version(need))
        {
            // Keep Other selected even if dictation retracts its last
            // words between drawing the choices and pressing Enter.
            resume = true;
            if !self.hears(need) && !field.text().trim().is_empty() {
                shown.choices.insert(i + 1, Choice::Send);
            }
        }
        // [missions.stop] Finishing a brief never selects Archive, even
        // when a resize puts the entire report in the side preview.
        let mut needs_choice = need.care
            || need.unchecked
            || need.kind == NeedKind::MissionResult
            || need.decision.is_some();
        if self.page.is_none() {
            let long = shown.text.len();
            let in_preview = |(width, rows)| whole(need, home, &beside(width, rows, cx)).2;
            if long > START + 1 && cx.beside.is_some_and(in_preview) {
                shown.beside = true;
            } else {
                // [queue.show-all] Count the field with its buttons so a tall
                // draft leaves room for the request.
                let answers = if !self.below && self.written.contains_key(&version(need)) {
                    self.answers(&shown, "", false, cx).len()
                } else {
                    pills(need, &shown.choices, None, &[], cx).len()
                };
                let room = shown.room(answers, home, cx);
                if self.below && long > room {
                    shown.choices = choices(need, Some(long), home, cx);
                    if long <= self.below_rows() {
                        shown.choices[0] = Choice::ShowAnswers;
                    }
                } else if !self.below && (long > SHORT || long > room) {
                    // Enter may open a draft. Sending an answer or
                    // archiving a long report requires a selection.
                    needs_choice |= !resume;
                    shown.inline = self.inline_page(need, cx, long, room);
                }
            }
        }
        let free = !needs_choice
            && !self
                .neutral
                .as_ref()
                .is_some_and(|v| is(need, v) || self.at.as_ref() == Some(v));
        // [queue.first] Enter on a draft opens it. Never substitute the
        // first suggested answer for a write-in that the person began.
        let first = if self.decisions.waiting(need)
            && !matches!(
                shown.choices[0],
                Choice::Compare | Choice::ShowAll(_) | Choice::ShowAnswers
            ) {
            None
        } else if free
            && resume
            && let Some(i) = shown.choices.iter().position(|c| *c == Choice::Write)
        {
            Some(i)
        } else {
            (free || !matches!(shown.choices[0], Choice::Answer(_))).then_some(0)
        };
        // Another width can offer other choices, and then the same place is another answer.
        let mut places = shown.choices.iter();
        let on = self.on.and_then(|on| places.position(|c| c.is(on)));
        // A mission or session can leave the feed while its button has the highlight.
        // Never let Enter answer the question in its place.
        shown.on = if opening
            || matches!(
                self.on,
                Some(Choice::Open | Choice::Read | Choice::Compare | Choice::RequestInfo)
            ) {
            on
        } else {
            on.or(first)
        };
        shown
    }

    /// The places of the items on screen. The one at `at` takes this many rows, and each of the
    /// others takes one.
    fn view(&self, count: usize, at: usize, rows: usize, cx: &Cx) -> Range<usize> {
        if self.open {
            return 0..count;
        }
        let few = match cx.tall {
            true => 3,
            false if thumbs(cx) || cx.rows < LOW => 0,
            false => 2,
        };
        if self.below {
            // The line above these rows says what the first of them asks.
            return at..count.min(at + 1 + few);
        }
        // A large pane keeps rows for the queue, also while nothing stands on them.
        let free = cx.room.map_or(0, |room| {
            (usize::from(room) + self.spare).saturating_sub(rows)
        });
        let most = 1 + free.saturating_sub(cx.tall.into()).max(few);
        // The one after it stays in view, as long as there is one.
        let last = at + 1 + usize::from(most > 1);
        let end = count.min(last.max(most));
        end.saturating_sub(most)..end
    }

    /// The visible range can start after a newly arrived request.
    fn in_view(&self, items: &[&Need], home: &Home, cx: &Cx) -> Range<usize> {
        let at = self.current(items);
        let shown = items.get(at).map(|need| self.shown(need, home, cx));
        let rows = shown.map_or(0, |shown| self.full(&shown, false, home, cx).len());
        self.view(items.len(), at, rows, cx)
    }

    /// Where the person reads. Another width has other rows, so they start again.
    fn reads(&self, shown: &Shown<'_>, cx: &Cx) -> Option<usize> {
        Some(self.page?.row(cx.width, shown.text.len()))
    }

    /// The current open item when it shows an inline text field.
    fn input_index(&self, home: &Home, cx: &Cx) -> Option<usize> {
        if self.between_forms(home, cx) {
            return None;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let index = self.current(&items);
        let need = items.get(index)?;
        let shown = self.shown(need, home, cx);
        let writes = cx.focused && self.edits(&shown);
        let visible = self.can_choose(&shown, cx)
            && shown.choices.contains(&Choice::Write)
            && (writes
                || need.reply == Reply::Text
                || self
                    .written
                    .get(&version(need))
                    .is_some_and(|field| !field.is_empty()));
        visible.then_some(index)
    }

    /// The highlight is on one of the choices.
    fn can_choose(&self, shown: &Shown<'_>, cx: &Cx) -> bool {
        self.reads(shown, cx)
            .is_none_or(|row| row == shown.text.len())
    }

    /// The highlight is on the open field, and the arrows move in its words.
    fn edits(&self, shown: &Shown<'_>) -> bool {
        self.writing && shown.choice() == Some(Choice::Write)
    }

    /// [queue.person-answers] Selecting Other lets typing start an answer.
    /// A draft highlighted on return waits for Enter or a tap.
    fn chose_write(&self, need: &Need) -> bool {
        self.on == Some(Choice::Write) && need.reply != Reply::Text
    }

    /// Up reached the group without choosing a button. Even when the buttons
    /// wrap, Down returns to the text instead of selecting the first answer.
    fn unselected_above(&self, shown: &Shown<'_>) -> bool {
        shown.on.is_none() && matches!(self.page, Some(PageFocus::Above { .. }))
    }

    /// The choice in another row that Up or Down leads to. Without one, the key isn't about the
    /// choices. Both the key and the words that name it ask here, so they agree.
    fn arrow(&self, shown: &Shown<'_>, code: Code, cx: &Cx) -> Option<Choice> {
        let need = shown.need;
        let sends = self.hears(need) && self.voice.sends();
        // Show all can hide a draft. Keep it for the reader without taking its arrows.
        if sends || self.edits(shown) || self.unselected_above(shown) {
            return None;
        }
        let enters = !self.can_choose(shown, cx);
        if enters {
            // Enter from below only if the request already has a default. Keep
            // an explicit choice, a draft, or a request with no selection.
            let first = self.reads(shown, cx) == Some(0) && code == Code::Up;
            if !first || self.on.is_some() || shown.on.is_none() || need.reply == Reply::Text {
                return None;
            }
        }
        let lines = pills(need, &shown.choices, shown.on, self.ticks(need), cx);
        // A text-only reply has a field in place of its first pill.
        let tap = if enters {
            ChoiceRows::bottom_left(&lines)?.1
        } else {
            let rows = ChoiceRows::new(&lines);
            rows.tap(rows.step(code)?)
        };
        let mut choices = shown.choices.iter().copied();
        choices.find(|choice| target(*choice, need) == tap.0)
    }

    /// The keys that choose a first answer, for the foot and for Enter without one. Up isn't
    /// among them, because it leads to the item above.
    fn first(&self, shown: &Shown<'_>, cx: &Cx) -> (&'static str, &'static str) {
        if completed(shown.need) {
            return (
                "←→ choose",
                "Use ← or → to choose what to do with the report.",
            );
        }
        match self.arrow(shown, Code::Down, cx) {
            Some(_) => ("←↓→ choose", CHOOSE_ROWS),
            None => ("←→ choose", CHOOSE),
        }
    }

    /// Enter sends what the person wrote or said, and the last row says so.
    fn is_on_words(&self, shown: &Shown<'_>, cx: &Cx) -> bool {
        let words = match shown.choice() {
            Some(Choice::Write) => self.writing,
            choice => choice == Some(Choice::Send),
        };
        words && self.can_choose(shown, cx)
    }

    /// Enter is a yes to a download, which has nothing to do with the request.
    fn asks(&self) -> bool {
        let now = self.voice.now();
        now.is_some_and(|now| now.state == State::Asking)
    }

    /// [queue.show-all] Once the person chooses an answer, its target is the
    /// request version. Paging through the text is independent of sending.
    fn send(&mut self, shown: &Shown<'_>, given: Given, home: &Home, cx: &Cx) -> Did {
        if !self.below
            && let Given::One(id) = &given
            && question_control(&shown.need.seen, id)
        {
            return self
                .open_question(shown.need, id, cx)
                .map_or(Did::Done, ask);
        }
        let need = shown.need;
        if self.decisions.waiting(need) {
            return Did::Done;
        }
        let opens = opens(need, &given);
        if opens && self.is_sent(need, true, cx) {
            return Did::Done;
        }
        let version = version(need);
        let words = self
            .written
            .get(&version)
            .map_or("", Field::text)
            .to_owned();
        // [queue.answer-once] Both editors reviewed the words with the
        // choices. Use the field and ticks themselves for a structured
        // reply. A newline or comma in a label is not a separator.
        if given.written().is_some()
            && vapor_proto::below::terminal_answers(need)
            && let Some(why) = vapor_core::question::terminal_edit_problem(words.trim())
        {
            return Did::And(Then::Say(why.into()));
        }
        let given = match given {
            Given::Text(_)
                if matches!(need.reply, Reply::Several { .. })
                    && vapor_proto::below::structured_choices(need) =>
            {
                Given::WithText {
                    picks: self.ticks(need).to_vec(),
                    text: words.trim().to_owned(),
                }
            }
            other => other,
        };
        self.refused.remove(&version);
        let rows = match self.open || self.page.is_some() {
            true => 0,
            false => self.full(shown, true, home, cx).len(),
        };
        self.sent.push(Sent {
            version,
            from: need.from.clone(),
            until: cx.now + HIDE,
            opens,
            given: given.clone(),
            words,
            taken: false,
            field: None,
        });
        if !opens {
            let last = self.items(home, cx).is_empty();
            self.clear = last.then_some((cx.now + CLEAR, rows));
            // Spoken words go out a moment after Enter, and the person can be elsewhere by then.
            if self.is_at(need) {
                self.stand(self.index, home, cx);
            }
        }
        ask(HomeRequest::Answer {
            need: need.id.clone(),
            seen: need.seen.clone(),
            given,
        })
    }

    /// Enter can open a larger view until someone chooses an answer or starts typing.
    fn enter_reads(&self, shown: &Shown<'_>) -> bool {
        shown.inline.is_some()
            && (shown.choice().is_none()
                || shown.need.reply == Reply::Text
                    && self.edits(shown)
                    && self
                        .written
                        .get(&version(shown.need))
                        .is_none_or(Field::is_empty))
    }

    fn act(&mut self, shown: &Shown<'_>, home: &Home, cx: &Cx) -> Did {
        if shown.choice().is_none() && self.opening_question(shown.need, cx) {
            return Did::Done;
        }
        if self.enter_reads(shown) {
            return self.perform(Choice::ShowAll(shown.text.len()), shown, home, cx);
        }
        let Some(choice) = shown.choice() else {
            if self.decisions.waiting(shown.need) {
                return Did::Done;
            }
            return Did::And(Then::Say(self.first(shown, cx).1.into()));
        };
        self.perform(choice, shown, home, cx)
    }

    fn perform(&mut self, choice: Choice, shown: &Shown<'_>, home: &Home, cx: &Cx) -> Did {
        let need = shown.need;
        match choice {
            Choice::Compare | Choice::RequestInfo => {
                self.writing = false;
                self.on = Some(choice);
                return self.decisions.begin(need, choice, cx);
            }
            Choice::ShowAll(_) | Choice::ShowAnswers => {
                let all = choices(need, None, home, cx);
                let answers = pills(need, &all, None, &[], cx).len();
                let fits = shown.text.len() <= shown.room(answers, home, cx);
                self.page = Some(if fits {
                    PageFocus::Above {
                        row: 0,
                        width: cx.width,
                    }
                } else {
                    PageFocus::Row(shown.inline.map_or(0, |page| page.range().start), cx.width)
                });
                // Someone who has words in the field comes back to them.
                self.on = self.writing.then_some(Choice::Write);
            }
            Choice::Answer(n) if ticks(need, n) => {
                let ticked = self.ticked.entry(version(need)).or_default();
                match ticked.binary_search(&n) {
                    Ok(at) => _ = ticked.remove(at),
                    Err(at) => ticked.insert(at, n),
                }
            }
            Choice::Answer(n) => {
                if let Reply::One { answers } | Reply::Several { answers } = &need.reply {
                    return self.send(shown, Given::One(answers[n].id.clone()), home, cx);
                }
            }
            Choice::Write if !self.writing => return self.begin_writing(need),
            Choice::Write => return self.write(shown, false, home, cx),
            Choice::Send if matches!(need.reply, Reply::One { .. }) => {
                // Keep the editor open if the client cannot accept the draft.
                self.on = Some(Choice::Write);
                self.writing = true;
                return self.write(shown, false, home, cx);
            }
            Choice::Send => return self.write(shown, true, home, cx),
            Choice::Later => return Did::And(self.put_off(need, home, cx)),
            Choice::Read => {
                if let Some(id) = &need.session {
                    return Did::And(Then::ReadMessage {
                        session: id.clone(),
                        request: version(need),
                    });
                }
            }
            Choice::Open => {
                if let Some(session) = &need.session {
                    return ask(HomeRequest::Open {
                        session: session.clone(),
                        from: None,
                        need: Some(need.id.clone()),
                    });
                }
                if let Some(id) = &need.mission {
                    return Did::And(Then::Tap(Which::Missions, Tap(format!("reveal {id}"))));
                }
            }
        }
        Did::Done
    }

    fn needs_draft(&self, need: &Need) -> bool {
        draft(need).is_some() && !self.written.contains_key(&version(need))
    }

    fn opening(&mut self, shown: &Shown<'_>) -> Option<&mut Opening> {
        let pending = self.reading.as_mut()?;
        (shown.choice() == Some(Choice::Write) && is(shown.need, &pending.version))
            .then_some(pending)
    }

    fn begin_writing(&mut self, need: &Need) -> Did {
        self.on = Some(Choice::Write);
        if !self.needs_draft(need) {
            self.writing = true;
            return Did::Done;
        }
        if self.reading.as_ref().is_some_and(|r| is(need, &r.version)) {
            return Did::Done;
        }
        self.reading = Some(Box::new(Opening {
            version: version(need),
            ..Opening::default()
        }));
        ask(HomeRequest::ReadAnswer {
            need: need.id.clone(),
            seen: need.seen.clone(),
        })
    }

    /// Sends what the person wrote, behind the answers that they ticked. `ticks` is whether
    /// these alone are an answer, too.
    fn write(&mut self, shown: &Shown<'_>, ticks: bool, home: &Home, cx: &Cx) -> Did {
        let need = shown.need;
        let ticked = self.ticks(need);
        // It stays until the item is gone, because the daemon may refuse the answer.
        let revision = version(need);
        let own = self.written.get(&revision).map_or("", Field::text).trim();
        let given = if !own.is_empty() {
            if let Some(&room) = self.draft_room.get(&revision) {
                // [queue.changed] Refuse before hiding the question or
                // moving the cursor to the prompt for a new session.
                if let Some(why) = vapor_vt::question::edit_problem(own, room) {
                    return Did::And(Then::Say(format!("{why} Choose Open to finish in Codex.")));
                }
                if vapor_core::typed_input::check(own).is_err() {
                    return Did::And(Then::Say(
                        "Choose Open to type this answer in Codex.".into(),
                    ));
                }
            }
            written_answer(need, ticked, own)
        } else if !ticks {
            return Did::Done;
        } else if ticked.is_empty() {
            return Did::And(Then::Say("Choose at least one answer.".into()));
        } else {
            Given::Several(ticked.iter().map(usize::to_string).collect())
        };
        self.send(shown, given, home, cx)
    }

    /// The item goes behind all the others.
    fn put_off(&mut self, need: &Need, home: &Home, cx: &Cx) -> Then {
        let count = self.items(home, cx).len();
        // Below a session, an item that waits by itself still gives back its rows.
        if count < 2 && !self.below {
            return Then::Say("Nothing else needs you.".into());
        }
        self.later.retain(|(id, _)| *id != need.id);
        self.later.push(version(need));
        // The next one takes its place. Behind the last one, the others begin again.
        let next = if self.index + 1 < count {
            self.index
        } else {
            0
        };
        self.stand(next, home, cx);
        let need = need.id.clone();
        Then::Ask(HomeRequest::Later { need })
    }

    /// The choices of an item, and the field for a written answer. `here` is whether the
    /// highlight is on them.
    fn answers(&self, shown: &Shown<'_>, name: &str, here: bool, cx: &Cx) -> Vec<Line> {
        let need = shown.need;
        let text = need.reply == Reply::Text;
        let writes = here && self.edits(shown);
        let empty = Field::default();
        let field = self.written.get(&version(need)).unwrap_or(&empty);
        let hears = self.hears(need);
        let spoken = self.voice.shown(field).filter(|_| hears);
        let field = spoken.as_ref().unwrap_or(field);
        // What the voice waits for, what it asks, or why it stopped.
        let note = self.voice.now().filter(|_| hears).and_then(|now| now.note);
        let note = note.or_else(|| self.unheard.clone()).filter(|_| writes);
        let note = note
            .iter()
            .flat_map(|note| flow(note, usize::from(cx.width), 0));
        let mut note: Vec<Line> = note
            .map(|(words, join)| row(need, Piece::new(Tone::Text, words)).joined(join))
            .collect();
        if writes && self.unheard.is_some() && self.voice.microphone_denied() {
            for (words, join) in flow(crate::voice::MICROPHONE_WHY, cx.width.into(), 0) {
                note.push(row(need, Piece::new(Tone::Dim, words)).joined(join));
            }
            let cue = if cx.width >= 34 {
                vec![
                    Piece::new(Tone::Dim, "Microphone  "),
                    Piece::new(Tone::Text, "Rex Server  "),
                    Piece::switch(true, Tone::Good),
                ]
            } else {
                vec![
                    Piece::new(Tone::Text, "Rex Server  "),
                    Piece::switch(true, Tone::Good),
                ]
            };
            note.push(Line::new(key(need), cue));
            if crate::guide::can_open_microphone_settings() {
                let label = if cx.width >= 30 {
                    "Open Microphone settings ↗"
                } else {
                    "Microphone settings ↗"
                };
                note.push(Line {
                    tap: Some(Tap(MICROPHONE_TAP.into())),
                    ..Line::new(
                        key(need),
                        vec![Piece::tap(Tone::Changed, label, MICROPHONE_TAP)],
                    )
                });
            }
        }
        let on = shown.on.filter(|_| here);
        let mut lines = pills(need, &shown.choices, on, self.ticks(need), cx);
        let takes = shown.choices.contains(&Choice::Write);
        if takes && text && field.is_empty() && !thumbs(cx) {
            hint(&mut lines, need, cx.width);
            (lines[0].cursor, lines[0].marked) = (writes.then_some(0), writes);
            lines.splice(1..1, note);
        } else if takes && (text || writes || !field.is_empty()) {
            let blank = thumbs(cx).then(Line::blank);
            let cx = Cx {
                rows: WRITTEN,
                focused: writes,
                ..*cx
            };
            let mut field = field.lines(name, HINT, &cx);
            // Several items can have a field, so each tap names its own.
            for line in &mut field {
                let pieces = line.left.iter_mut().filter_map(|piece| match piece {
                    Piece::Text { tap, .. } => tap.as_mut(),
                    Piece::Bar { .. }
                    | Piece::Curve(_)
                    | Piece::Preview { .. }
                    | Piece::Mark(_)
                    | Piece::Switch { .. }
                    | Piece::Keycap(_) => None,
                });
                for tap in line.tap.iter_mut().chain(pieces) {
                    tap.0 = format!("{} {}", tap.0, key(need));
                }
            }
            let at = if text { 0 } else { lines.len() };
            lines.splice(at..at, blank.into_iter().chain(field).chain(note));
        }
        for line in &mut lines {
            line.key = name.into();
            line.indent = INDENT;
        }
        lines
    }

    /// The open item, with its choices. `here` is whether it has the highlight.
    fn full(&self, shown: &Shown<'_>, here: bool, home: &Home, cx: &Cx) -> Vec<Line> {
        let need = shown.need;
        let mut lines = open_title(need, home, cx, shown.title_rows);
        lines[0].marked = here;
        lines.extend(held(need, cx));
        let all = shown.text.len();
        let mut answers = self.answers(shown, &key(need), here, cx);
        let mut text = if shown.beside {
            let mut text = shown.text[..START].to_vec();
            let more = format!("{} more lines", all - START);
            text.push(Line {
                more: true,
                ..row(need, Piece::new(Tone::Dim, more))
            });
            text
        } else if matches!(shown.choices[0], Choice::ShowAll(_)) {
            // Use the space above Show all below a live session.
            let free = usize::from(cx.rows).saturating_sub(lines.len() + answers.len());
            shown.text[..all.min(free.max(self.below_rows()))].to_vec()
        } else if self.below || all < 2 || suspended_form(need) {
            shown.text.clone()
        } else {
            // Identify the visible lines even when consecutive pages repeat
            // the same words. The wheel and the input guard use these keys.
            let range = shown.inline.map_or(0..all, Pages::range);
            let mut text = shown.text[range.clone()].to_vec();
            let name = rows(need, cx);
            for (line, index) in text.iter_mut().zip(range) {
                line.review = Some(format!("{name}/{index}"));
            }
            if let Some(mut controls) = shown.inline.and_then(|page| page.controls(cx.width)) {
                controls.key = key(need);
                controls.indent = INDENT;
                controls.tap = Some(item(need));
                text.push(controls);
            }
            text
        };
        // Keep permissions separate. Typing an Other answer can add Send,
        // so its buttons must not change the question's review time.
        let adds_send = !self.below
            && matches!(need.reply, Reply::One { .. })
            && shown.choices.contains(&Choice::Write);
        if let [text] = &mut *text
            && need.kind != NeedKind::Permission
            && need.reply != Reply::Text
            && !adds_send
            && pills(need, &shown.choices, None, self.ticks(need), cx).len() == 1
        {
            let words = text.left.iter().chain(&answers[0].left);
            if words.map(Piece::width).sum::<usize>() < usize::from(cx.width) {
                text.left.push(Piece::new(Tone::Text, "  "));
                text.left.append(&mut answers.remove(0).left);
            }
        }
        if !thumbs(cx) {
            // A tap that isn't about an answer brings the item into the preview.
            for line in &mut answers {
                line.tap.get_or_insert_with(|| item(need));
            }
        }
        lines.extend(text);
        lines.extend(answers);
        lines
    }

    fn page_size(&self, shown: &Shown<'_>, cx: &Cx) -> usize {
        let answers = self.answers(shown, "", self.can_choose(shown, cx), &reading(cx));
        page(answers.len(), cx)
    }

    /// Only the request uses numbered keys so the arrows resume at the
    /// edge of the text even when the choices stay pinned above it.
    fn alone(&self, need: &Need, home: &Home, cx: &Cx) -> Vec<Line> {
        let shown = self.shown(need, home, cx);
        let at = self.reads(&shown, cx).unwrap_or(0);
        let mut lines = open_title(need, home, cx, 1);
        lines[0].stick = Stick::Top;
        let name = rows(need, cx);
        let here = cx.focused && at == shown.text.len();
        let mut answers = self.answers(&shown, &format!("{name} choices"), here, &reading(cx));
        if here {
            let on = if self.unselected_above(&shown) {
                ChoiceRows::bottom_left(&answers).map(|(row, _)| row)
            } else {
                let lit = |piece: &Piece| matches!(piece, Piece::Text { tone: Tone::On, .. });
                answers.iter().position(|line| line.left.iter().any(lit))
            };
            answers[on.unwrap_or(0)].marked = true;
        }
        let size = page(answers.len(), cx);
        if pin_answers(answers.len(), cx) {
            for line in &mut answers {
                line.stick = Stick::Top;
            }
        }
        lines.extend(answers);
        lines.extend(held(need, cx).into_iter().map(|line| Line {
            key: format!("{name} held"),
            ..line
        }));
        for (n, line) in shown.text.into_iter().enumerate() {
            lines.push(Line {
                key: format!("{name}/{}", n / size * size),
                marked: cx.focused && n == at,
                tap: None,
                ..line
            });
        }
        lines
    }
}

#[cfg(feature = "desktop")]
impl Queue {
    fn can_select_request(&self, home: &Home) -> bool {
        !self.open
            && !self.decisions.open()
            && self.page.is_none()
            && !self.is_busy()
            && self.unheard.is_none()
            && self.waiting(home).is_none()
            && self.finished.is_empty()
            && !self.asks()
    }
}

impl Part for Queue {
    #[cfg(feature = "desktop")]
    fn desktop_inbox<'a>(&'a self, home: &'a Home, cx: &Cx) -> crate::view::DesktopInbox<'a> {
        let (items, selected) = self.displayed(home, cx);
        crate::view::DesktopInbox {
            question: items
                .get(selected)
                .and_then(|n| self.question_status(n, cx)),
            selected,
            items,
            can_select: self.can_select_request(home),
        }
    }

    #[cfg(feature = "desktop")]
    fn desktop_request(&mut self, home: &Home, cx: &Cx, index: usize) -> bool {
        let inbox = self.desktop_inbox(home, cx);
        if !inbox.can_select
            || index >= inbox.items.len()
            || inbox.items[index].until.is_some_and(|end| end <= cx.now)
        {
            return false;
        }
        // A read-only preview can occupy one row during a redraw.
        // Resolve a deliberate move in the live list before standing.
        let selected = inbox.items[index];
        if !self.is_at(selected) {
            let Some(at) = self
                .items(home, cx)
                .iter()
                .position(|n| n.id == selected.id)
            else {
                return false;
            };
            self.stand(at, home, cx);
        } else if reveal_button(selected, cx.now).is_some() && !self.opening_question(selected, cx)
        {
            // Selecting this request in the reader supersedes the
            // button highlighted in the terminal. Presentation is
            // still required before the shortcut can run.
            self.on = None;
        }
        true
    }

    #[cfg(feature = "desktop")]
    fn desktop_question<'a>(&self, home: &'a Home, cx: &Cx) -> Option<&'a Need> {
        // The reader can retain a withdrawn preview. Only a live form
        // in Home can accept a reviewed answer.
        if !self.can_select_request(home) || self.revealing(cx).is_some() {
            return None;
        }
        let items = self.items(home, cx);
        let need = *items.get(self.current(&items))?;
        let form = desktop_form(need)?;
        if self.sent.iter().any(|s| is(need, &s.version))
            || self.reading.is_some()
            || self.draft_room.contains_key(&version(need))
            || (!form.writable && self.written.contains_key(&version(need)))
            || self.desktop_selected(need).is_none()
            || need.until.is_some_and(|until| until <= cx.now)
        {
            return None;
        }
        let options = choices(need, None, home, cx);
        ((0..form.choices).all(|i| options.contains(&Choice::Answer(i)))
            && (!form.writable || options.contains(&Choice::Write)))
        .then_some(need)
    }

    #[cfg(feature = "desktop")]
    fn desktop_selected(&self, need: &Need) -> Option<u16> {
        let Some(picks) = self.ticked.get(&version(need)) else {
            return Some(0);
        };
        if !picks.is_sorted_by(|a, b| a < b) {
            return None;
        }
        picks.iter().try_fold(0u16, |mask, &i| {
            (i < 16 && ticks(need, i)).then(|| mask | (1 << i))
        })
    }

    #[cfg(feature = "desktop")]
    fn resume_answer(
        &mut self,
        home: &Home,
        cx: &Cx,
        need: &Need,
        answer: vapor_core::presentation::AnswerState,
    ) {
        use vapor_core::presentation::AnswerStage;
        // Move first. Never focus a suggested answer that Return could
        // immediately submit when the person switches to the terminal.
        let Some(i) = self.items(home, cx).iter().position(|n| *n == need) else {
            return;
        };
        self.stand(i, home, cx);
        self.neutral = self.at.clone();
        self.writing = answer.stage == AnswerStage::Write;
        if answer.stage != AnswerStage::Select {
            self.on = Some(Choice::Write);
        }
    }

    #[cfg(feature = "desktop")]
    fn desktop_ticks(&mut self, need: &Need, picks: u16) {
        if matches!(need.reply, Reply::Several { .. }) {
            let selected: Vec<_> = (0..16).filter(|i| picks & (1 << i) != 0).collect();
            if selected.is_empty() {
                self.ticked.remove(&version(need));
            } else {
                self.ticked.insert(version(need), selected);
            }
        }
    }

    #[cfg(feature = "desktop")]
    fn desktop_words(&self, need: &Need) -> Option<&Field> {
        self.written.get(&version(need))
    }

    #[cfg(feature = "desktop")]
    fn desktop_write(
        &mut self,
        home: &Home,
        cx: &Cx,
        need: &Need,
        edit: &mut dyn FnMut(&mut Field) -> bool,
    ) -> bool {
        self.desktop_question(home, cx) == Some(need)
            && desktop_form(need).is_some_and(|f| f.writable)
            && edit(self.written.entry(version(need)).or_default())
    }

    #[cfg(feature = "desktop")]
    fn desktop_answer(
        &mut self,
        home: &Home,
        cx: &Cx,
        expected: &Need,
        choice: vapor_core::presentation::AnswerState,
        reviewed: &Given,
    ) -> Option<Did> {
        let need = self.desktop_question(home, cx)?;
        let text = self.desktop_words(need).map_or("", Field::text);
        let given = desktop_given(need, choice, text)?;
        if need != expected
            || !choice.ready
            || &given != reviewed
            || matches!(need.reply, Reply::Several { .. })
                && self.desktop_selected(need)? != choice.selected
        {
            return None;
        }
        // The native reader has its own disclosure receipt. The hidden terminal may have zero rows.
        let shown = self.shown(need, home, cx);
        Some(self.send(&shown, given, home, cx))
    }

    fn set_spare_rows(&mut self, rows: usize) {
        self.spare = rows;
    }

    fn scroll_request(&mut self, name: &str, by: ScrollBy, home: &Home, cx: &Cx) -> bool {
        if self.decisions.open() {
            return false;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let Some(need) = items.get(self.current(&items)) else {
            return false;
        };
        if key(need) != name {
            return false;
        }
        let Some(page) = self.shown(need, home, cx).inline else {
            return false;
        };
        self.scroll = Some((rows(need, cx), page.destination(by)));
        true
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let cx = &under(cx);
        if let Some(lines) = self.decisions.lines(home, cx) {
            return lines;
        }
        if let Some(at) = self.waiting(home) {
            let mut lines = vec![Line::new(
                "waiting",
                vec![Piece::new(Tone::Title, &self.from)],
            )];
            if !home.needs.is_empty() {
                for text in wrap("Waiting for the question to return.", cx.width.into(), 0) {
                    lines.push(Line::new("waiting", vec![Piece::new(Tone::Dim, text)]));
                }
            }
            let empty = Field::default();
            let field = self.written.get(at).unwrap_or(&empty);
            lines.extend(field.lines(
                "waiting",
                HINT,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            ));
            return lines;
        }
        if let Some(Left { from, field, .. }) = self.finished() {
            let close = |key: &str, piece| Line {
                tap: Some(Tap(CLOSE_FINISHED.into())),
                ..Line::new(key, vec![piece])
            };
            let mut lines = vec![close(FINISHED, Piece::new(Tone::Title, from))];
            for (text, join) in flow(NOTICE, cx.width.into(), 0) {
                lines.push(close(FINISHED, Piece::new(Tone::Dim, text)).joined(join));
            }
            // The last row tells the person what Esc does.
            lines.last_mut().unwrap().asks = true;
            lines.extend(field.lines(
                FINISHED,
                HINT,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            ));
            for line in &mut lines {
                line.indent = INDENT;
            }
            return lines;
        }
        let (items, at) = self.displayed(home, cx);
        let waiting = self.between_forms(home, cx);
        let Some(need) = items.get(at) else {
            // What stands below moves up only once, together with these words.
            let row = Line {
                key: HEAD.into(),
                form: Form::Title,
                ..Line::blank()
            };
            return vec![row; self.clear(cx).unwrap_or(0)];
        };
        if self.page.is_some() && !waiting {
            return self.alone(need, home, cx);
        }
        let shown = self.shown(need, home, cx);
        let mut open = if waiting {
            Self::opening_rows(need, home, cx)
        } else {
            self.full(&shown, cx.focused, home, cx)
        };
        let view = self.view(items.len(), at, open.len(), cx);
        let mut lines = Vec::new();
        for n in view.clone() {
            // On a phone, the row above belongs to the thumb as well.
            if thumbs(cx) && n > view.start {
                lines.push(Line::blank());
            }
            if n != at {
                lines.push(peek(items[n], home, cx));
                continue;
            }
            lines.append(&mut open);
            if !waiting && cx.tall && at + 1 < view.end {
                let arrows = [Code::Up, Code::Down];
                let keys = match arrows.map(|code| self.arrow(&shown, code, cx).is_some()) {
                    [true, true] => "↑↓ choose · L later",
                    [true, false] => "↑ choose · L later",
                    [false, true] => "↓ choose · L later",
                    [false, false] => "↑↓ switch · L later",
                };
                lines.push(next(items.len() - at - 1, keys, cx));
            }
        }
        lines
    }

    fn head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        if let Some(head) = self.decisions.head() {
            return Some(head);
        }
        let (items, at) = self.displayed(home, cx);
        let head = Head::of(Which::Queue);
        // An answer to an earlier question is still there, and closes before anything else.
        let ended = self.finished().is_some();
        if items.is_empty() {
            if ended || self.waiting(home).is_some() {
                return Some(head);
            }
            self.clear(cx)?;
            let working = |session: &&Session| session.state == SessionState::Working;
            let working = home.sessions.iter().filter(working).count();
            let words = |words| Token::new(Tone::Dim, format!("{working} {words}"));
            let working = match working {
                0 => Token::none(),
                1 => words("session working"),
                _ => words("sessions working"),
            };
            let clear = Token::new(Tone::Good, "All clear");
            let sign = Piece::new(Tone::Good, "✓");
            return Some(Head::about(sign, vec![clear, working.or(1, "")]));
        }
        let tone = if home.needs.iter().any(stops) {
            Tone::Pulse
        } else {
            Tone::Name
        };
        let count = Token::new(tone, items.len().to_string());
        let kinds = |short, most| kinds(&items, short, most);
        let all = usize::MAX;
        let kinds = Token::new(Tone::Dim, kinds(false, all))
            .or(1, kinds(true, all))
            .or(3, kinds(true, 2))
            .or(4, "");
        if self.waiting(home).is_some() {
            return Some(head.left(vec![count]).right(vec![kinds]));
        }
        if let Some(now) = self.voice.now() {
            let head = head.left(self.voice.head(&now)).right(vec![kinds]);
            return Some(head.tap(KEYS[0].0));
        }
        let keys = Token::new(Tone::Dim, "←↑↓→ ↵").or(2, "");
        // Entering from below can move the highlight before the tap
        // arrives. Bind the heading to the request on the painted frame.
        let rest = || format!("rest {}", key(items[at]));
        if !ended && items.iter().all(|n| self.decisions.waiting(n)) {
            let waiting = Head {
                name: "Waiting for info",
                sign: Piece::new(Tone::Dim, "…"),
                ..head
            };
            return Some(waiting.left(vec![count]).right(vec![keys]).tap(rest()));
        }
        if !ended && items.iter().all(|need| completed(need)) {
            let results = Head {
                name: RESULTS,
                sign: sign(items[0]),
                ..head
            };
            return Some(results.left(vec![count]).right(vec![keys]).tap(rest()));
        }
        let head = if !ended
            && items
                .iter()
                .all(|n| completed(n) || self.decisions.waiting(n))
        {
            Head {
                name: "Updates",
                sign: Piece::new(Tone::Dim, "•"),
                ..head
            }
        } else {
            head
        };
        let head = head.left(vec![count]).right(vec![kinds, keys]);
        Some(if ended {
            head.tap(CLOSE_FINISHED)
        } else {
            head.tap(rest())
        })
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        let cx = &under(cx);
        if let Some(foot) = self.decisions.foot() {
            return foot;
        }
        let dim = |text: &str| Token::new(Tone::Dim, text);
        let items = self.items(home, cx);
        let ends = |words| Foot {
            left: Vec::new(),
            right: vec![dim(words)],
        };
        if self.waiting(home).is_some() {
            return ends("Esc back");
        } else if self.finished().is_some() {
            return ends("Esc close");
        }
        if self.between_forms(home, cx) {
            return ends(
                match (
                    self.index > 0 && !items.is_empty(),
                    self.index < items.len(),
                ) {
                    (true, true) => "↑↓ switch",
                    (true, false) => "↑ previous",
                    (false, true) => "↓ next",
                    _ => "",
                },
            );
        }
        let Some(need) = items.get(self.current(&items)) else {
            return Foot::default();
        };
        let shown = self.shown(need, home, cx);
        let all = shown.text.len();
        // A wheel or a tap can be several pages away from the keyboard highlight.
        // The pager reports the range that is actually on screen.
        if !self.can_choose(&shown, cx) && !self.hears(need) {
            return Foot {
                left: vec![Token::new(Tone::Text, line_count(all))],
                right: vec![
                    dim("↑↓ pages and choices").or(1, "↑↓ move").or(2, ""),
                    dim("Esc back").or(3, "Back").tap("Esc"),
                ],
            };
        }
        let (does, enter) = match shown.choice() {
            Some(Choice::Answer(0)) if keep_or_archive(need) => {
                ("Close the mission’s tabs".into(), "↵ archive")
            }
            Some(Choice::Answer(1)) if keep_or_archive(need) => {
                ("Dismiss this notice".into(), "↵ keep")
            }
            Some(Choice::ShowAll(rows)) => (line_count(rows), "↵ show all"),
            Some(Choice::ShowAnswers) => (String::new(), "↵ show answers"),
            Some(Choice::Compare) => ("Before and after".into(), "↵ compare"),
            Some(Choice::RequestInfo) => ("Ask a follow-up".into(), "↵ write"),
            Some(Choice::Answer(n)) => {
                let answer = &answers(need)[n];
                let does = match &answer.covers {
                    // The answer itself stands in the row below, in full.
                    covers if self.below => covers.clone().unwrap_or_default(),
                    Some(covers) => format!("{}: {covers}", answer.label),
                    None if decision::allowed(need) => format!("{}. {}", n + 1, answer.label),
                    None => answer.label.clone(),
                };
                let enter = match answer.opens {
                    true => "↵ open",
                    false if answer.id == REVEAL_QUESTION => "↵ show",
                    false if question_control(&need.seen, &answer.id) => "↵ use",
                    false if ticks(need, n) => "↵ choose",
                    false => "↵ send",
                };
                (does, enter)
            }
            Some(Choice::Write) if self.enter_reads(&shown) => (line_count(all), "↵ read"),
            Some(Choice::Write) if self.writing => ("Your own words".into(), "↵ send · Esc back"),
            Some(Choice::Write) if self.reading.as_ref().is_some_and(|r| is(need, &r.version)) => {
                ("Opening your draft".into(), "Esc cancel")
            }
            Some(Choice::Write) if draft(need).is_some() => ("Your draft".into(), "↵ edit"),
            Some(Choice::Write) => ("Your own words".into(), "↵ write"),
            Some(Choice::Send) if matches!(need.reply, Reply::One { .. }) => {
                ("Your own words".into(), "↵ send")
            }
            Some(Choice::Send) => {
                let ticked = self.ticks(need).iter().map(|n| words(need, *n));
                (ticked.collect::<Vec<_>>().join(", "), "↵ send")
            }
            Some(Choice::Later) if self.below && items.len() < 2 => {
                ("One row until you answer".into(), "↵ later")
            }
            Some(Choice::Later) => ("Behind the others".into(), "↵ later"),
            Some(Choice::Read) => ("Latest message".into(), "↵ read"),
            Some(Choice::Open) if need.session.is_none() && report_with_findings(need) => {
                ("Show findings".into(), "↵ open")
            }
            Some(Choice::Open) if need.session.is_none() => ("Mission details".into(), "↵ open"),
            Some(Choice::Open) => ("The session".into(), "↵ open"),
            None if self.opening_question(need, cx) => (OPENING.into(), self.first(&shown, cx).0),
            None if shown.inline.is_some() => (line_count(all), "↵ read"),
            None if self.decisions.waiting(need) => ("Decision stays open".into(), "←→ choose"),
            None if keep_or_archive(need) => ("Keep or archive".into(), self.first(&shown, cx).0),
            None => ("Choose an answer".into(), self.first(&shown, cx).0),
        };
        let least = does.width().min(TITLE);
        let kind = (!self.below).then(|| dim(called(need)).or(1, ""));
        let mut left: Vec<_> = kind.into_iter().collect();
        left.push(Token::title(Tone::Text, does, least));
        left.extend(login(need, home).map(|login| dim(&login.name).or(2, "")));
        let [speak, cancel, send] = KEYS.map(|(name, _)| name.to_owned());
        let right = match self.voice.now().filter(|_| self.hears(need)) {
            Some(now) => {
                // In a low pane the heading with this sign can be out of view.
                left = self.voice.head(&now);
                let taps = Taps {
                    speak,
                    cancel,
                    enter: send,
                };
                let sends = self.voice.sends() || self.is_on_words(&shown, cx);
                let does = if sends { "send" } else { "read" };
                self.voice.keys(&now, "↵", does, taps)
            }
            None if self.writing && self.voice.hears() => {
                let key = dim("F2 voice").or(1, "F2").tap(speak);
                [key]
                    .into_iter()
                    .chain(enter.split(" · ").map(dim))
                    .collect()
            }
            None if shown.choice().is_none() && shown.inline.is_some() => {
                vec![dim(self.first(&shown, cx).0).or(1, "←→"), dim(enter)]
            }
            None => enter.split(" · ").map(dim).collect(),
        };
        Foot { left, right }
    }

    /// What led to a request is in the session that asks.
    fn looks_at(&self, name: &str, home: &Home) -> Vec<String> {
        let need = home.needs.iter().find(|need| has(need, name));
        need.and_then(|need| need.session.clone())
            .into_iter()
            .collect()
    }

    fn preview_head(&self, name: &str, home: &Home, cx: &Cx) -> Option<Head> {
        if self.between_forms(home, cx) {
            return None;
        }
        let need = home.needs.iter().find(|need| has(need, name))?;
        let least = need.from.width().min(headroom(need, cx.width, cx.now));
        let title = Token::title(Tone::Title, &need.from, least);
        let wait = Token::of(wait(need, cx.now).0);
        let head = Head::about(sign(need), vec![title]);
        let right = who(need, home, cx).into_iter().chain([wait]);
        Some(head.right(right.collect()))
    }

    fn preview(&self, name: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if self.between_forms(home, cx) {
            return Vec::new();
        }
        let mut items = self.items(home, cx).into_iter();
        let Some(need) = items.find(|need| has(need, name)) else {
            return Vec::new();
        };
        let cx = beside(cx.width, cx.rows, cx);
        let (mut lines, past, fits) = whole(need, home, &cx);
        // The answers come after the last word of the request, and both are in view together.
        // Otherwise the person reads it in the queue, page by page.
        let mut choices = choices(need, (!fits).then_some(0), home, &cx);
        choices.retain(|choice| !matches!(choice, Choice::ShowAll(_)));
        if self.opening_question(need, &cx) {
            choices.retain(|c| !matches!(c, Choice::Answer(_)));
        }
        let mut answers = pills(need, &choices, None, self.ticks(need), &cx);
        if need.reply == Reply::Text && choices.contains(&Choice::Write) {
            hint(&mut answers, need, cx.width);
        }
        for line in &mut answers {
            line.indent = INDENT;
        }
        lines.extend(answers);
        if let Some(last) = tiles::last_words(past) {
            lines.extend(context(
                need,
                last,
                cx.width.into(),
                choices.contains(&Choice::Read),
            ));
        }
        let left = usize::from(cx.rows).saturating_sub(lines.len() + 1);
        let recent = need.session.as_ref().and_then(|id| home.recent(id));
        let more = recent.is_some_and(|recent| recent.more);
        // The latest step stays reachable below a long message when scrolling.
        let record = tiles::record(&tiles::steps(past), cx.width + INDENT, left.max(4), more);
        if !record.is_empty() {
            lines.push(Line::blank());
            lines.extend(record);
        }
        for line in &mut lines {
            line.key = key(need);
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        let cx = &under(cx);
        if self.decisions.open() {
            return self.decisions.key(key, home, cx);
        }
        if let Some(field) = self.waiting_field(home) {
            if key == Key::plain(Code::Esc) {
                return Did::Pass;
            }
            field.key(
                key,
                &Cx {
                    rows: WRITTEN,
                    ..*cx
                },
            );
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            if key == Key::plain(Code::Esc) {
                self.finished.pop_front();
                if self.finished.is_empty() {
                    self.stand(self.index, home, cx);
                    // Esc from the prompt leaves the cursor there.
                    self.writing &= cx.focused;
                }
            } else {
                field.key(
                    key,
                    &Cx {
                        rows: WRITTEN,
                        ..*cx
                    },
                );
            }
            return Did::Done;
        }
        let spoke = self.spoken.is_some();
        if self.hear(home, cx) {
            // The answer has just gone out, and the key was meant for what stood here before.
            return match key.letter() {
                Some(_) => Did::Pass,
                None => Did::Done,
            };
        }
        // Nobody confirmed the last words, and the person hasn't seen that yet.
        if spoke && self.unheard.is_some() && key.code == Code::Enter {
            return Did::Done;
        }
        let items = self.items(home, cx);
        if cx.focused && self.between_forms(home, cx) {
            // The read-only preview isn't in the live list. Its next
            // neighbor has moved up to the place it held.
            let at = self.index.min(items.len());
            match key.code {
                Code::Up if at > 0 => self.stand(at - 1, home, cx),
                Code::Down if at < items.len() => self.stand(at, home, cx),
                Code::Enter => return Did::Done,
                _ => return Did::Pass,
            }
            return Did::Done;
        }
        let index = self.current(&items);
        let Some(need) = items.get(index).copied() else {
            return Did::Pass;
        };
        if !cx.focused {
            // The prompt has nothing to close, and passed on its Esc.
            let close = self.open && key.code == Code::Esc;
            self.open &= !close;
            return if close { Did::Done } else { Did::Pass };
        }
        if self.at.is_some() && !self.is_at(need) {
            self.replace_selection(index, home, cx);
        } else if self.at.is_none() {
            self.stand(index, home, cx);
        }
        if key.code == Code::Esc && self.reading.take().is_some() {
            return Did::Done;
        }
        self.unheard = None;
        self.voice.clear_microphone_denied();
        let shown = self.shown(need, home, cx);
        if let Some(page) = shown.inline
            && key == Key::plain(key.code)
            && matches!(key.code, Code::PageUp | Code::PageDown)
        {
            let by = if key.code == Code::PageDown {
                ScrollBy::Next
            } else {
                ScrollBy::Prev
            };
            self.scroll = Some((rows(need, cx), page.destination(by)));
            return Did::Done;
        }
        let sends = self.hears(need) && self.voice.sends();
        if self.hears(need) {
            // After Enter only the last words are missing, so a letter isn't one of them.
            if sends && key.letter().is_some() {
                return Did::Pass;
            }
            let moves = sends && matches!(key.code, Code::Up | Code::Down);
            // The last words can be on their way while another answer has the highlight, or only
            // the start of the request fits by now.
            let enter = key == Key::plain(Code::Enter) && !sends && !self.asks();
            let other = enter && !self.is_on_words(&shown, cx);
            if other {
                self.stop();
            }
            let field = self.written.entry(version(need)).or_default();
            if !moves && !other && self.voice.key(key, field) {
                if !self.voice.is_open() {
                    self.spoken = None;
                }
                return Did::Done;
            }
        }
        let chooses = self.can_choose(&shown, cx);
        if let Some(pending) = self.opening(&shown) {
            // A plain arrow can leave before typing starts. Once there
            // are edits, move within those words. Esc cancels the read.
            let cursor = matches!(key.code, Code::Home | Code::End)
                || matches!(key.code, Code::Left | Code::Right | Code::Up | Code::Down)
                    && (!pending.edits.is_empty() || key.shift || key.alt || key.ctrl);
            if key.letter().is_some()
                || edit_key(key)
                || cursor
                || key.code == Code::Enter && (key.alt || key.shift)
            {
                return pending.push(DraftEdit::Key(key));
            }
            if key.code == Code::Enter {
                return Did::Done;
            }
        }
        if chooses && shown.choice() == Some(Choice::Write) && !sends && !self.needs_draft(need) {
            // Someone who moved to "Other…" and types means the answer, and so does a voice.
            let speaks = key == Key::plain(Code::F2) && self.voice.hears();
            // [queue.changed] After a resize, the first Enter can be
            // held back while the buttons move. Editing a draft we
            // already opened must not clear the new-session prompt.
            let edits = self.written.contains_key(&version(need)) && edit_key(key);
            let starts = self.chose_write(need) && (key.letter().is_some() || speaks || edits);
            if self.writing || starts {
                let field = self.written.entry(version(need)).or_default();
                if speaks {
                    self.writing = true;
                    // The last words for another item can still be on their way.
                    if !self.voice.is_open() {
                        self.voice.speak(field);
                        self.spoken = Some(version(need));
                    }
                    return Did::Done;
                }
                let cx = Cx {
                    rows: WRITTEN,
                    ..*cx
                };
                if field.key(key, &cx) != Typed::Pass {
                    self.writing = true;
                    return Did::Done;
                }
                // The answers stand above the field, and the words stay in it.
                let back = matches!(key.code, Code::Up | Code::Esc);
                if self.writing && back && need.reply != Reply::Text {
                    self.writing = false;
                    return Did::Done;
                }
            }
        }
        if key.ctrl || key.alt {
            return Did::Pass;
        }
        if let Code::Char('l' | 'L') = key.code {
            let then = self.put_off(need, home, cx);
            if sign_in(need) && !matches!(then, Then::Ask(_)) {
                return Did::And(then);
            }
            // The next letter can be part of the same word, so it can't go into a field.
            self.writing = false;
            return Did::Letter(Some(then));
        }
        if sign_in(need)
            && matches!(
                key.code,
                Code::Char(_) | Code::Delete | Code::Backspace | Code::F2
            )
            && !matches!(key.code, Code::Char('?' | '/'))
        {
            return Did::And(Then::SignIn {
                request: version(need),
                opened: false,
            });
        }
        let last = shown.choices.len() - 1;
        let to = |on: usize| (Some(shown.choices[on.min(last)]), false);
        let before = shown.on.map_or(0, |on| on.saturating_sub(1));
        if !key.shift
            && let Some(choice) = self.arrow(&shown, key.code, cx)
        {
            self.on = Some(choice);
            if chooses {
                return Did::Done;
            }
        }
        match (key.code, self.page) {
            // The loop holds back Enter alone while an item is new, so no other key may do this.
            (Code::Enter, _) if chooses && !key.shift => return self.act(&shown, home, cx),
            (Code::Tab, _) if chooses && key.shift => (self.on, self.writing) = to(before),
            (Code::Left, _) if chooses => (self.on, self.writing) = to(before),
            (Code::Tab | Code::Right, _) if chooses => {
                (self.on, self.writing) = to(shown.on.map_or(0, |on| on + 1));
            }
            (Code::Enter | Code::Tab | Code::Left | Code::Right, _) => {}
            (Code::Up | Code::PageUp | Code::Down | Code::PageDown, Some(at)) if !key.shift => {
                let down = matches!(key.code, Code::Down | Code::PageDown);
                self.page =
                    Some(at.step(down, cx.width, shown.text.len(), self.page_size(&shown, cx)));
            }
            (Code::Esc, Some(_)) => (self.page, self.on) = (None, None),
            (Code::Esc, None) if self.open => self.open = false,
            (Code::Up, None) if index > 0 => self.stand(index - 1, home, cx),
            (Code::Down, None) if index + 1 < items.len() => self.stand(index + 1, home, cx),
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn take_back(&mut self, asked: Option<&HomeRequest>, home: &Home, cx: &Cx) {
        if let Some(HomeRequest::Later { need }) = asked {
            self.later.retain(|(id, _)| id != need);
            if let Some(index) = self
                .items(home, cx)
                .iter()
                .position(|item| &item.id == need && sign_in(item))
            {
                self.stand(index, home, cx);
            }
        }
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if self.decisions.open() {
            return self.decisions.tap(tap, 0, home, &under(cx));
        }
        if tap.0 == MICROPHONE_TAP {
            self.voice.open_microphone_settings();
            return Did::Done;
        }
        if let Some((_, code)) = KEYS.iter().find(|(name, _)| tap.0 == *name) {
            // A key in the same moment can have moved the highlight to an item that nobody read.
            let items = self.items(home, &under(cx));
            let here = items.get(self.current(&items));
            if *code == Code::Enter && !here.is_some_and(|need| self.hears(need)) {
                return Did::Done;
            }
            return self.key(Key::plain(*code), home, cx);
        }
        if let Some(index) = self.sends_spoken(tap, home, cx) {
            if !self.is_at(self.items(home, &under(cx))[index]) {
                self.stand(index, home, &under(cx));
            }
            self.on = Some(Choice::Send);
            return self.key(Key::plain(Code::Enter), home, cx);
        }
        self.stop();
        if self.finished().is_some() {
            if tap.0 == CLOSE_FINISHED {
                return self.key(Key::plain(Code::Esc), home, cx);
            }
            return Did::Done;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        if let Some(name) = tap.0.strip_prefix("rest ") {
            if self.revealing(cx).is_some() {
                return Did::Done;
            }
            let Some(at) = items.iter().position(|n| key(n) == name) else {
                return Did::Done;
            };
            let open = std::mem::take(&mut self.open);
            if !self.is_at(items[at]) || self.page.is_some() {
                self.stand(at, home, cx);
            }
            // With all of them in view, there is nothing to open.
            self.open = !open && self.in_view(&items, home, cx).len() < items.len();
            return Did::Done;
        }
        if let Some(index) = items.iter().position(|need| *tap == item(need)) {
            if !self.is_at(items[index]) {
                self.stand(index, home, cx);
            } else if items[index].reply == Reply::Text
                && self.page.is_none()
                && self
                    .shown(items[index], home, cx)
                    .choices
                    .contains(&Choice::Write)
            {
                self.on = Some(Choice::Write);
                self.writing = true;
            }
            // The title of an item that stands by itself leads back.
            self.page = None;
            return Did::Done;
        }
        for (index, need) in items.iter().enumerate() {
            let shown = self.shown(need, home, cx);
            let hit = |choice: &Choice| target(*choice, need) == tap.0;
            let Some(on) = shown.choices.iter().position(hit) else {
                continue;
            };
            if !self.is_at(need) {
                self.stand(index, home, cx);
            }
            self.page = self.page.map(|page| page.above(cx.width));
            self.on = Some(shown.choices[on]);
            // A tap on the field edits it. Enter or Send submits the draft.
            if shown.choices[on] == Choice::Write {
                return self.begin_writing(need);
            }
            self.writing = false;
            let on = Some(on);
            return self.act(&Shown { on, ..shown }, home, cx);
        }
        Did::Done
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        if self.decisions.open() {
            return self.decisions.tap(tap, cell, home, &under(cx));
        }
        if tap.0 == MICROPHONE_TAP {
            return self.tap(tap, home, cx);
        }
        // These do what a key does, and the recording may go on.
        if KEYS.iter().any(|(name, _)| tap.0 == *name) || self.sends_spoken(tap, home, cx).is_some()
        {
            return self.tap(tap, home, cx);
        }
        self.stop();
        let drawn = Cx {
            rows: WRITTEN,
            ..under(cx)
        };
        if let Some(field) = self.waiting_field(home) {
            field.tap(tap, cell, &drawn);
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            if field.tap(tap, cell, &drawn) {
                return Did::Done;
            }
            return self.tap(tap, home, cx);
        }
        for (index, need) in self.items(home, cx).into_iter().enumerate() {
            let own = format!(" {}", key(need));
            let Some(place) = tap.0.strip_suffix(&own) else {
                continue;
            };
            if self.needs_draft(need) {
                continue;
            }
            if self.hears(need) && self.voice.sends() {
                return Did::Done;
            }
            // Buttons share this suffix. A tap on Later must not create
            // an empty draft to select when the person comes back.
            let revision = version(need);
            let mut blank = Field::default();
            let field = self.written.get_mut(&revision).unwrap_or(&mut blank);
            if field.tap(&Tap(place.into()), cell, &drawn) {
                self.written.entry(revision).or_insert(blank);
                if !self.is_at(need) {
                    self.stand(index, home, cx);
                }
                self.page = self.page.map(|page| page.above(drawn.width));
                self.on = Some(Choice::Write);
                self.writing = true;
                return Did::Done;
            }
        }
        self.tap(tap, home, cx)
    }

    fn has_input(&self, home: &Home, cx: &Cx) -> bool {
        if self.decisions.open() {
            return self.decisions.editing();
        }
        self.waiting(home).is_some()
            || self.finished().is_some()
            || self.input_index(home, cx).is_some()
    }

    fn focus_input(&mut self, home: &Home, cx: &Cx) -> bool {
        if self.voice.is_open() {
            return true;
        }
        let drawn = Cx {
            rows: WRITTEN,
            ..under(cx)
        };
        if self.decisions.open() {
            if let Some(field) = self.decisions.field() {
                field.tap_beside(&drawn);
                return true;
            }
            return false;
        }
        if let Some(field) = self.waiting_field(home) {
            field.tap_beside(&drawn);
            return true;
        }
        if let Some(field) = self.finished_field() {
            field.tap_beside(&drawn);
            return true;
        }
        let Some(index) = self.input_index(home, cx) else {
            return false;
        };
        let cx = &under(cx);
        let items = self.items(home, cx);
        let need = items[index];
        if !self.is_at(need) {
            self.stand(index, home, cx);
        }
        self.on = Some(Choice::Write);
        self.writing = true;
        let field = self.written.entry(version(need)).or_default();
        field.tap_beside(&drawn);
        true
    }

    fn field(&mut self) -> Option<&mut Field> {
        if self.decisions.open() {
            return self.decisions.field();
        }
        if self.writing {
            return Some(self.written.entry(self.at.clone()?).or_default());
        }
        self.finished_field()
    }

    fn private_paste_target(&self) -> Option<&(String, String)> {
        self.decisions.question()
    }

    fn paste(&mut self, text: &str, home: &Home, cx: &Cx) -> Did {
        if self.decisions.open() {
            return self.decisions.paste(text);
        }
        if let Some(field) = self.waiting_field(home) {
            field.paste(text);
            return Did::Done;
        }
        if let Some(field) = self.finished_field() {
            field.paste(text);
            return Did::Done;
        }
        if self.between_forms(home, cx) {
            return Did::Pass;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let Some(need) = items.get(self.current(&items)) else {
            return Did::Pass;
        };
        if sign_in(need) {
            return Did::And(Then::SignIn {
                request: version(need),
                opened: false,
            });
        }
        let shown = self.shown(need, home, cx);
        if let Some(pending) = self.opening(&shown) {
            return pending.push(DraftEdit::Paste(text.to_owned()));
        }
        let on = shown.choice() == Some(Choice::Write) && self.can_choose(&shown, cx);
        let takes = self.writing || self.chose_write(need);
        if !on || !takes || self.voice.sends() || self.needs_draft(need) {
            return Did::Pass;
        }
        self.stop();
        self.writing = true;
        self.written.entry(version(need)).or_default().paste(text);
        Did::Done
    }

    fn go_to(&mut self, key: &str, home: &Home, cx: &Cx) {
        if let Some(index) = self.items(home, cx).iter().position(|n| n.id == key) {
            self.stand(index, home, cx);
            self.neutral = self.at.clone();
            self.writing = false;
        }
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        // Home can be showing the editor that replaced a queued
        // question while the keyboard stayed in the prompt.
        if self.finished().is_some()
            || self.revealing(cx).is_some()
            || from == From::Above && self.at.is_some() && self.at == self.neutral
        {
            return;
        }
        let cx = &under(cx);
        let items = self.items(home, cx);
        let at = if from == From::Below {
            self.in_view(&items, home, cx).end.saturating_sub(1)
        } else {
            self.expanded_question(&items).unwrap_or(0)
        };
        self.stand(at, home, cx);
    }

    fn leave(&mut self) {
        self.stop();
        self.revealing = None;
        self.decisions.close();
        self.expanded = None;
        (self.at, self.index, self.on, self.page) = (None, 0, None, None);
        self.writing = false;
    }

    fn focus(&mut self, here: bool, _home: &Home, _cx: &Cx) {
        if here {
            self.voice.close_guide();
        }
    }

    fn open(&self) -> bool {
        self.open || self.page.is_some() || self.finished().is_some() || self.decisions.open()
    }

    fn inspected(&self) -> Option<&str> {
        self.decisions.comparing()
    }

    fn anchor_choices(&mut self, visible: Range<usize>, cx: &Cx) -> bool {
        let Some(page) = &mut self.page else {
            return false;
        };
        let width = under(cx).width;
        let row = match *page {
            PageFocus::Above { row, width: w } if w == width && visible.contains(&row) => row,
            _ => visible.start,
        };
        *page = PageFocus::Above { row, width };
        true
    }

    fn resume_page(&mut self, key: &str, nth: usize, down: bool, cx: &Cx) -> bool {
        let (Some(page), Some((_, first))) = (&mut self.page, page_key(key)) else {
            return false;
        };
        let edge = first + nth;
        let row = if down {
            edge + 1
        } else {
            edge.saturating_sub(1)
        };
        *page = PageFocus::Row(row, under(cx).width);
        // At the top, let the same Up continue from the first row into the choices.
        down || edge != 0
    }

    fn has_draft(&self) -> bool {
        self.has_unsaved_draft()
            || !self.finished.is_empty()
            || self.written.values().any(|field| !field.is_empty())
    }

    fn has_unsaved_draft(&self) -> bool {
        self.decisions.has_draft()
    }

    fn is_busy(&self) -> bool {
        self.voice.is_open()
    }

    fn set_motion(&mut self, enabled: bool) {
        self.voice.set_motion(enabled);
    }

    fn hush(&mut self) -> bool {
        let spoken = self.spoken.as_ref();
        let field = spoken.and_then(|spoken| self.written.get_mut(spoken));
        field.is_some_and(|field| self.voice.hush(field))
    }

    fn interrupt(&mut self, key: Key) -> bool {
        let spoken = self.spoken.as_ref();
        let field = spoken.and_then(|spoken| self.written.get_mut(spoken));
        let taken = field.is_some_and(|field| self.voice.key(key, field));
        if !self.voice.is_open() {
            self.spoken = None;
        }
        taken
    }

    fn misheard(&mut self) -> bool {
        std::mem::take(&mut self.misheard)
    }

    fn reveal_question(
        &mut self,
        version: &(String, String),
        home: &Home,
        cx: &Cx,
    ) -> Option<HomeRequest> {
        self.reveal(version, home, cx)
    }

    fn wants(&mut self, _home: &Home, _cx: &Cx) -> Option<HomeRequest> {
        self.wish.take()
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        self.decisions.changed(home);
        // A pending Enter needs a live form too. Keep the last dictated words
        // in this draft, even when they arrive after the client reconnects.
        if self.spoken.is_some()
            && home
                .needs
                .iter()
                .any(|n| self.hears(n) && suspended_form(n))
        {
            if self.voice.sends() {
                self.interrupt(Key::plain(Code::Esc));
            } else {
                self.stop();
            }
        }
        self.hear(home, &under(cx));
        // The highlight went on before the microphone was open.
        if !cx.focused {
            self.hush();
        }
        let needs = &home.needs;
        self.ends = needs.iter().filter_map(|need| need.until).collect();
        // Once the daemon has them last too, its order counts, with what other screens put off.
        let here = |need: &&Need| self.later.iter().any(|v| is(need, v));
        let last: Vec<_> = needs.iter().rev().take_while(here).map(version).collect();
        self.later
            .retain(|v| !last.contains(v) && needs.iter().any(|n| is(n, v)));
        // Below a session, they can outlive their question.
        if !self.below {
            self.ticked.retain(|v, _| needs.iter().any(|n| is(n, v)));
        }
        let is_of = |need: &Need, rows: &str| {
            let width = rows.strip_prefix(&key(need));
            width.is_some_and(|width| width.starts_with(' '))
        };
        let current = |rows: &str| needs.iter().any(|need| is_of(need, rows));
        self.scroll = self.scroll.take().filter(|(rows, _)| current(rows));
        let cx = &under(cx);
        let items = self.items(home, cx);
        let selected = self
            .at
            .as_ref()
            .and_then(|(id, _)| items.iter().position(|need| need.id == *id));
        // A replacement can keep the ID and still offer a field of its own.
        let same = selected.filter(|&index| self.is_at(items[index]));
        if same.is_some_and(|index| self.decisions.waiting(items[index]))
            && matches!(
                self.on,
                Some(Choice::Answer(_) | Choice::Write | Choice::Send | Choice::RequestInfo)
            )
        {
            self.on = None;
            self.writing = false;
            self.reading = None;
        }
        if self.writing
            && let Some(at) = &self.at
            && !same.is_some_and(|i| {
                suspended_form(items[i])
                    || choices(items[i], None, home, cx).contains(&Choice::Write)
            })
        {
            self.writing = false;
            let mut field = self.written.remove(at).unwrap_or_default();
            if self.spoken.as_ref() == Some(at) {
                self.voice.stop(&mut field);
            }
            // Without any words, a field below a session would only stand in the way.
            let nothing = self.below && field.is_empty();
            // A question that takes only words has its field open when nobody is there, too.
            let went = |sent: &Sent| sent.gave(at, field.text());
            if self.below && self.sent.iter().any(went) {
                // The daemon's word decides about them.
                self.written.insert(at.clone(), field);
            } else if keeps(self.below, at) && !nothing {
                let from = std::mem::take(&mut self.from);
                self.finished.push_front(Left::new(from, field, at.clone()));
                // Whoever was writing is at these words, whatever else is asked.
                self.behind = false;
            }
        }
        // What stood in the field when an answer went out, and whether the daemon has it.
        let answered = self.sent.iter().map(|sent| {
            let has = self.below && sent.taken && sent.given.written().is_some();
            (sent.version.clone(), sent.words.clone(), has)
        });
        let answered: Vec<_> = answered.collect();
        // Those words are done, also when another answer followed them.
        let has = |v: &(String, String), field: &Field| {
            let mut answered = answered.iter();
            answered.any(|(of, words, has)| *has && of == v && field.text() == words)
        };
        // While the daemon says nothing, somebody can answer again. The words wait for each of
        // these answers.
        let mut held = Vec::new();
        self.sent.retain_mut(|sent| {
            if needs.iter().any(|n| is(n, &sent.version)) {
                return true;
            }
            // Below a session, words that somebody began beside a chosen answer wait for the
            // daemon's word, too.
            let waits = sent.awaits_text() || self.below && !sent.taken;
            if waits && sent.field.is_none() {
                let field = self.written.remove(&sent.version);
                // Without any words, it would only hide its question once that is back.
                let hides = |field: &Field| self.below && field.is_empty();
                sent.field = field.filter(|field| !hides(field) && !has(&sent.version, field));
            }
            if sent.field.is_some() {
                held.push(sent.version.clone());
            }
            sent.field.is_some() || waits && held.contains(&sent.version)
        });
        self.refused.retain(|v, from| {
            if needs.iter().any(|n| is(n, v)) {
                return true;
            }
            if let Some(field) = self.written.remove(v)
                && keeps(self.below, v)
                && !field.is_empty()
                && !has(v, &field)
            {
                let left = Left::new(std::mem::take(from), field, v.clone());
                self.finished.push_back(left);
            }
            false
        });
        // Below a session, the client has the keys most of the time. Whoever left a begun answer
        // there comes back to it, also without its question.
        if self.below {
            // What went out as an answer is done. What they wrote after that isn't.
            let done = |v: &(String, String), field: &Field| {
                let mut answered = answered.iter();
                answered.any(|(of, words, _)| of == v && field.text() == words)
            };
            let gone = self.written.iter().filter(|(v, field)| {
                !needs.iter().any(|need| is(need, v)) && !field.is_empty() && !done(v, field)
            });
            let mut gone: Vec<_> = gone.map(|(v, _)| v.clone()).collect();
            gone.sort();
            for version in gone {
                let field = self.written.remove(&version).unwrap_or_default();
                let left = Left::new("Question".into(), field, version);
                self.finished.push_back(left);
            }
        }
        self.written.retain(|v, _| needs.iter().any(|n| is(n, v)));
        self.draft_room.retain(|v, _| self.written.contains_key(v));
        if self.finished().is_some() || self.follow_question(&items, home, cx) {
            return;
        }
        if let Some(index) = same {
            self.index = index;
            self.from.clone_from(&items[index].from);
        } else if let Some(index) = selected.filter(|&i| self.decisions.showing(items[i])) {
            // [queue.changed] Only the pane's answer draft changed. Keep the
            // panel and associate the underlying choices with the latest edit.
            self.index = index;
            self.at = Some(version(items[index]));
            self.reading = None;
        } else if self.at.is_some() {
            self.replace_selection(selected.unwrap_or(self.index), home, cx);
        } else {
            self.open &= !items.is_empty();
            // [queue.next] The first question is already expanded while
            // the keyboard is in the prompt. Keep its place when a new
            // request moves ahead of it, without entering its editor.
            // A disconnected feed suspends its buttons under the same
            // version. A follow-up waiting on the agent yields its place
            // to the next question the person can answer.
            if !self.below && self.expanded_question(&items).is_none() {
                self.expanded = items
                    .first()
                    .filter(|n| n.kind == NeedKind::Question && !self.decisions.waiting(n))
                    .map(|n| version(n));
            }
        }
    }

    /// An answered item comes back when the daemon has kept it until then. The time until an
    /// asker stops waiting shows minutes, and seconds once less than one is left.
    fn changes_at(&self, now: Secs) -> Option<Secs> {
        let back = self.sent.iter().map(|sent| sent.until);
        let back = back.chain(self.revealing.as_ref().and_then(|r| r.until));
        let ends = self.ends.iter().filter(|end| **end > now);
        let ends = ends.map(|end| match end - now {
            0..60 => now + 1,
            left => now + left % 60 + 1,
        });
        let clear = self.clear.map(|(until, _)| until);
        back.chain(ends).chain(clear).filter(|at| *at > now).min()
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, cx: &Cx) -> Did {
        if !self.below
            && let HomeRequest::Answer {
                need,
                seen,
                given: Given::One(id),
            } = to
            && question_control(seen, id)
        {
            self.reveal_reply(need, seen, &reply);
            return Did::Done;
        }
        if matches!(
            to,
            HomeRequest::Compare { .. } | HomeRequest::RequestInfo { .. }
        ) {
            return self.decisions.reply_to(to, reply, home);
        }
        if let HomeRequest::ReadAnswer { need, seen } = to {
            let revision = (need.clone(), seen.clone());
            let Some(pending) = self.reading.take_if(|r| r.version == revision) else {
                return Did::Done;
            };
            if !cx.focused
                || self.at.as_ref() != Some(&revision)
                || self.on != Some(Choice::Write)
                || !home
                    .needs
                    .iter()
                    .any(|n| is(n, &revision) && self.needs_draft(n))
            {
                return Did::Done;
            }
            let (text, room, picks) = match reply {
                HomeReply::AnswerDraft { text, room } => (text, Some(room), Vec::new()),
                HomeReply::PaneDraft { text, picks } => (text, None, picks),
                HomeReply::Refused { say, .. } => return Did::And(Then::Say(say)),
                _ => return Did::Done,
            };
            let mut field = Field::default();
            if field.set(&text.0) && field.text() == text.0 {
                field.move_to_end();
                let fits = pending.apply(&mut field, cx);
                if let Some(room) = room {
                    self.draft_room.insert(revision.clone(), room);
                }
                if !picks.is_empty() {
                    self.ticked.entry(revision.clone()).or_insert(picks);
                }
                self.written.insert(revision, field);
                self.writing = true;
                if !fits {
                    return Did::And(Then::Say(FULL.into()));
                }
            }
            return Did::Done;
        }
        let sent = match to {
            HomeRequest::Answer { need, seen, given } => self.sent.iter().position(|sent| {
                (&sent.version.0, &sent.version.1) == (need, seen)
                    && !sent.taken
                    && sent.given == *given
            }),
            _ => None,
        };
        let HomeReply::Refused { why, say } = reply else {
            if let Some(index) = sent {
                if self.sent[index].opens {
                    let sent = self.sent.remove(index);
                    let Some(need) = home.needs.iter().find(|n| is(n, &sent.version)) else {
                        return Did::Done;
                    };
                    if sign_in(need) {
                        return Did::And(Then::SignIn {
                            request: sent.version,
                            opened: true,
                        });
                    }
                    return Did::And(Then::Say(GOES_ON.into()));
                }
                let sent = &mut self.sent[index];
                sent.taken = true;
                if let Some(field) = sent.field.take() {
                    let sent = self.sent.remove(index);
                    // Somebody can have written on after the answer went out.
                    let more = !field.is_empty() && field.text() != sent.words;
                    if keeps(self.below, &sent.version) && more {
                        let left = Left::new(sent.from, field, sent.version);
                        self.finished.push_back(left);
                    }
                }
            }
            return Did::Done;
        };
        self.clear = None;
        // Below its session, the sign in front of the words says enough.
        let says = |from: &str| {
            if self.below {
                say.clone()
            } else {
                format!("{from}: {say}")
            }
        };
        // A refusal belongs to the version we sent, even if its ID has been reused.
        let say = if let Some(index) = sent {
            let message = says(&self.sent[index].from);
            let mut sent = self.sent.remove(index);
            // The words of a question that is gone go on to the next answer that is on its way.
            let gone = !home.needs.iter().any(|n| is(n, &sent.version));
            let next = self.sent.iter_mut().find(|next| {
                gone && !next.taken && next.field.is_none() && next.version == sent.version
            });
            if let Some(next) = next {
                next.field = sent.field.take();
            }
            if sent.awaits_text() {
                // [queue.changed] Enter can cross a poll renewal. Keep a client's draft
                // with the same form. Below a session, wait until the question goes.
                let keep = keeps(self.below, &sent.version);
                let ended =
                    !self.below && (why == Refusal::Gone || why == Refusal::Changed && keep);
                // A field already taken out of the list stays with the old question.
                if !ended && sent.field.is_none() && !gone {
                    self.refused.insert(sent.version, sent.from);
                } else if let Some(field) =
                    sent.field.or_else(|| self.written.remove(&sent.version))
                {
                    if self.at.as_ref() == Some(&sent.version) {
                        self.writing = false;
                    }
                    if keep {
                        let left = Left::new(sent.from, field, sent.version);
                        self.finished.push_back(left);
                    }
                }
            } else if let Some(field) = sent.field.filter(|field| !field.is_empty()) {
                // Its question is gone, and nobody took the answer that somebody chose there.
                let left = Left::new(sent.from, field, sent.version);
                self.finished.push_back(left);
            }
            message
        } else if let HomeRequest::Later { need } = to {
            let message = match home.needs.iter().find(|n| n.id == *need) {
                Some(n) => says(&n.from),
                None => say,
            };
            self.later.retain(|(id, _)| id != need);
            message
        } else {
            say
        };
        Did::And(Then::Say(say))
    }

    /// Keep the field and its title. The body of a request can contain a secret.
    fn save(&self) -> Value {
        let written = self
            .written
            .iter()
            .filter(|((_, seen), field)| !seen.starts_with("question-") && !field.is_empty());
        let written: Value = written
            .map(|((id, seen), field)| (id.clone(), serde_json::json!([seen, field.save()])))
            .collect();
        let place = self
            .at
            .as_ref()
            .filter(|(_, seen)| self.finished().is_none() && !seen.starts_with("question-"))
            .map(|at| Place {
                version: at.clone(),
                from: self.from.clone(),
                choice: self.on,
                page: self.page,
                writing: self.writing,
                open: self.open,
            });
        if place.is_none() && self.finished.is_empty() && self.ticked.is_empty() {
            return written;
        }
        let finished: Vec<_> = self
            .finished
            .iter()
            .map(|left| (&left.from, left.field.save()))
            .collect();
        let ticked: Vec<_> = self
            .ticked
            .iter()
            .filter(|((_, seen), _)| !seen.starts_with("question-"))
            .collect();
        serde_json::json!({ "written": written, "place": place, "finished": finished, "ticked": ticked })
    }

    fn restore(&mut self, mut saved: Value) {
        // Older screens saved just the map of drafts, with a pair for each ID.
        if saved["written"].is_object() {
            if let Ok(place) = serde_json::from_value::<Place>(saved["place"].take())
                && !place.version.1.starts_with("question-")
            {
                self.at = Some(place.version);
                self.from = place.from;
                self.on = place.choice;
                self.page = place.page;
                self.writing = place.writing;
                self.open = place.open;
            }
            if let Ok(fields) =
                serde_json::from_value::<Vec<(String, Value)>>(saved["finished"].take())
            {
                for (title, saved) in fields {
                    let mut field = Field::default();
                    field.restore(saved);
                    self.finished.push_back(Left {
                        from: title,
                        field,
                        of: None,
                    });
                }
            }
            if let Ok(ticked) = serde_json::from_value::<Vec<((String, String), Vec<usize>)>>(
                saved["ticked"].take(),
            ) {
                for (version, picks) in ticked {
                    if !version.1.starts_with("question-") {
                        self.ticked.insert(version, picks);
                    }
                }
            }
            saved = saved["written"].take();
        }
        let Value::Object(saved) = saved else {
            return;
        };
        for (id, value) in saved {
            // Older saves have only the ID. We cannot tell which question they answered.
            if let Ok((seen, field)) = serde_json::from_value::<(String, Value)>(value)
                && !seen.starts_with("question-")
            {
                self.written.entry((id, seen)).or_default().restore(field);
            }
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
