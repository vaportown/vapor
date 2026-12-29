// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a session did last: in a tile among the others, and in the preview.
//!
//! The words come from the client's own record of the conversation, so they look the same for
//! every client and wrap at any width.
//!
//! A tile answers one question before anyone reads it. A red ground needs the person, a lit
//! one works, and one without a ground is done. The mark before the title says the same
//! without colors. A lower tile first loses what the session did, then what it said, and then
//! its summary.

use crate::ends;
use crate::find::{self, Marked};
use crate::fit::{self, Token};
use crate::picker::{self, short};
use crate::view::{self, CellWidth, Cx, Ground, Head, Line, Piece, Tap, Tone, age, cut, wrap};
use crate::{doing, queue};
use std::borrow::Cow;
use std::path::Path;
use vapor_core::choice;
use vapor_core::find::Text;
use vapor_core::usage_outlook::{day, when};
use vapor_proto::home::{
    Chapter, Client, Effort, Family, Home, LineKind, Live, Login, Moment, MomentKind, Need,
    NeedKind, Recent, Secs, Session, SessionState, TurnEnd,
};

pub(crate) mod activity;

/// Rows reserved around the transcript for the title, activity, summary, and model.
const HEAD: usize = 4;
/// A ground of its own needs a row of words and a blank one on each side. A lower tile has only
/// its head, and the ground lies behind that.
const LOWEST: usize = HEAD + 3;
/// The verbs stand in a column of their own, so that what they are about lines up.
const VERB: usize = 8;
/// Cells for the age of a session, or for the time or the day it was closed, with a space before.
const AGE: usize = 8;
/// Rows of a command, or of what the person asked. The session itself has the rest.
const LONG: usize = 6;

/// Puts a text into pieces, such as with the letters that a search found.
pub(crate) type Mark<'a> = dyn Fn(&str, Text, Tone) -> Vec<Piece> + 'a;

/// A session among the others, in at most `cx.rows` rows.
pub fn tile(session: &Session, recent: Option<&Recent>, home: &Home, cx: &Cx) -> Vec<Line> {
    let projects = crate::sessions::projects::Projects::default();
    let labels = Labels {
        group: None,
        project: projects.name(session, home),
    };
    in_group(session, recent, home, cx, labels)
}

pub(crate) struct Labels<'a> {
    pub group: Option<&'a str>,
    pub project: Option<&'a str>,
}

pub(crate) fn in_group(
    session: &Session,
    recent: Option<&Recent>,
    home: &Home,
    cx: &Cx,
    labels: Labels,
) -> Vec<Line> {
    let height = usize::from(cx.rows);
    // The closed ones stand in a list, and none of them waits for anyone.
    let tone = match session.state {
        SessionState::Closed if height < 2 => Tone::Dim,
        _ => Tone::Title,
    };
    // [sessions.live] Give the second row to the answer as soon as it arrives.
    let needs = current_subtitle(session) || (height == 2 && local_reply(session, home).is_some());
    // Give a command or question both rows when it needs them.
    let metadata = session.state != SessionState::Closed
        && (height >= 3
            || height == 2
                && !needs
                && (cx.tiles || session.launch.as_ref().is_some_and(|l| l.changed)));
    let reserve = metadata && !needs;
    let room = height.saturating_sub(1 + usize::from(reserve)).min(2);
    let name = Marked::default().plain(&session.title);
    let wrap = room > usize::from(needs);
    // A group named after the project uses the same badge as the project.
    let separate_group = labels.group.is_some_and(|group| {
        !labels
            .project
            .is_some_and(|project| group.eq_ignore_ascii_case(project))
    });
    let mut rows = if height == 2 && needs && cx.width >= 50 && !separate_group {
        // The request takes the second row. Keep the login and model in the
        // title when they fit, including the optional slot for a PR count.
        let sign = Token::of(sign(session, home)).cells(1);
        let title = Token::title(tone, &*session.title, session.title.width().min(30)).gap(" ");
        let project = labels.project.map_or_else(Token::none, |name| {
            let (tone, name) = project(name, 12);
            Token::new(tone, labels.group.unwrap_or(&name)).or(7, "")
        });
        let [client, login] = login(session, home, cx);
        let mut model = model_word(session, home);
        if ultra(session).is_none() {
            model = model.optional();
        }
        let (tone, age) = updated(session, home.live(&session.id), cx);
        let right = vec![
            project,
            client.gap("  "),
            login.gap(" "),
            model.gap("  "),
            Token::new(tone, age).gap("  "),
        ];
        vec![fit::line(vec![sign, title], right, cx.width)]
    } else {
        label(session, name, home, cx, labels, tone, wrap)
    };
    let room = room.saturating_sub(rows.len() - 1);
    let now = (room > usize::from(needs))
        .then(|| doing::above(session, home, cx.width.saturating_sub(2)))
        .flatten();
    let room = room - usize::from(now.is_some());
    rows.extend(now.map(|line| Line { indent: 2, ..line }));
    let below = subtitle(session, home, cx, room, Tone::Dim);
    rows.extend(below.into_iter().map(row));
    if height >= LOWEST {
        rows.resize(HEAD - usize::from(metadata), Line::blank());
        rows.extend(body(session, past(session, recent), cx, height - HEAD));
    }
    if metadata && rows.len() < height {
        rows.resize(height - 1, Line::blank());
        rows.push(Line {
            indent: 2,
            ..fit::line(
                identity(session, home, cx),
                branch(session),
                cx.width.saturating_sub(2),
            )
        });
    }
    if height < LOWEST {
        return low(session, rows, cx);
    }
    whole(session, rows, height)
}

/// The age always fits. Keep space for a custom group,
/// and for the project if it leaves at least 16 cells for the title.
pub(crate) fn label(
    session: &Session,
    name: Marked,
    home: &Home,
    cx: &Cx,
    labels: Labels,
    tone: Tone,
    wrap: bool,
) -> Vec<Line> {
    let mut top = title(session, Vec::new(), home, cx);
    let mut width = under(cx).saturating_sub(top.right[0].width() + 2);
    let mut badge = labels.project.map(|name| project(name, 12));
    if let Some(group) = labels.group.filter(|name| !name.is_empty()) {
        let tone = badge
            .take_if(|(_, name)| name.eq_ignore_ascii_case(group))
            .map_or(Tone::Dim, |(tone, _)| tone);
        // The group can be longer than a whole tile after a resize.
        let name = cut(group, width.saturating_sub(4));
        if !name.is_empty() {
            width -= name.width() + 3;
            top.right
                .splice(0..0, [Piece::new(tone, name), Piece::new(Tone::Dim, "   ")]);
        }
    }
    if let Some((color, badge)) = badge
        && width >= badge.width() + 18
    {
        width -= badge.width() + 2;
        top.right.splice(
            0..0,
            [Piece::new(color, badge), Piece::new(Tone::Dim, "  ")],
        );
    }
    let next = if wrap { under(cx) } else { 0 };
    let (first, rest) = name.title(tone, width, next);
    top.left.extend(first);
    if !ends::apart(session.effort, session.ultra).1 {
        top.metadata = view::Metadata::Gap;
    }
    let mut rows = vec![top];
    rows.extend(rest.map(row));
    rows
}

/// A tile that has room for its title and what stands under it, and for nothing else.
pub(crate) fn low(session: &Session, mut rows: Vec<Line>, cx: &Cx) -> Vec<Line> {
    let height = usize::from(cx.rows);
    if height > 2 {
        rows.resize(height, Line::blank());
        rows = on(ground(session), 0, under(cx), rows);
    }
    whole(session, rows, height)
}

/// Every row of a tile is one thing to point at and to open.
pub(crate) fn whole(session: &Session, mut rows: Vec<Line>, height: usize) -> Vec<Line> {
    rows.truncate(height);
    for row in &mut rows {
        row.key.clone_from(&session.id);
        row.tap = Some(open(session));
    }
    rows
}

fn ground(session: &Session) -> Ground {
    match session.state {
        SessionState::NeedsYou => Ground::Alarm,
        SessionState::Working => Ground::Soft,
        _ => Ground::None,
    }
}

/// What a session said last and what it did since, on the ground that shows its state.
fn body(session: &Session, moments: &[Moment], cx: &Cx, height: usize) -> Vec<Line> {
    // One cell stays free at the right end of the ground.
    let width = under(cx).saturating_sub(1);
    let ground = ground(session);
    // Red says that a session needs someone, so it is there without any words, too.
    if ground == Ground::None || moments.is_empty() && ground == Ground::Soft {
        return gist(moments, width, 6, height, Tone::Dim);
    }
    // While it works, what it does matters more than what it said.
    let said = if ground == Ground::Soft { 3 } else { 6 };
    let mut rows = vec![Line::blank()];
    rows.extend(gist(moments, width, said, height - 2, Tone::Quiet));
    rows.resize(height, Line::blank());
    on(ground, 1, width, rows)
}

/// The heading above the preview of a session: its title and its age, as in its row.
pub(crate) fn heading(session: &Session, home: &Home, cx: &Cx) -> Head {
    let title = session.title.width().min(headroom(session, home, cx));
    let title = Token::title(Tone::Title, &*session.title, title);
    let (tone, when) = updated(session, home.live(&session.id), cx);
    let when = Token::new(tone, when);
    let head = Head::about(sign(session, home), vec![title]).right(vec![when]);
    head.tap(open(session).0)
}

/// The cells for the title in that heading.
fn headroom(session: &Session, home: &Home, cx: &Cx) -> usize {
    usize::from(Head::room(cx.width))
        .saturating_sub(updated(session, home.live(&session.id), cx).1.width() + 2)
}

/// More about a session: its title, where it runs, what goes on, its chapters, and what it did
/// last. `chapters` has the newest one first. Everything fits in `cx.rows`, so the newest words
/// are in view.
pub fn preview(
    session: &Session,
    recent: Option<&Recent>,
    chapters: &[&Chapter],
    home: &Home,
    cx: &Cx,
) -> Vec<Line> {
    let plain = |text: &str, _: Text, tone: Tone| vec![Piece::new(tone, text)];
    let name = start(&session.title, under(cx).saturating_sub(AGE), 3);
    let mut name = name
        .into_iter()
        .map(|row| vec![Piece::new(Tone::Title, row)]);
    let mut title = title(session, name.next().unwrap_or_default(), home, cx);
    title.tap = Some(open(session));
    let rows = std::iter::once(title).chain(name.map(row)).collect();
    about(rows, session, recent, (chapters, 0), home, cx, &plain)
}

/// The same under the [`heading`], after a search or without one. `mark` puts the letters that
/// matched into pieces of their own, and the chapter with this number in the list is in view.
pub(crate) fn found(
    session: &Session,
    recent: Option<&Recent>,
    chapters: (&[&Chapter], usize),
    home: &Home,
    cx: &Cx,
    mark: &Mark<'_>,
) -> Vec<Line> {
    let mut name = Vec::new();
    // The list and the heading cut a long title, so here is the place to read it.
    if session.title.width() > headroom(session, home, cx) {
        name = start(&session.title, under(cx), 3);
    }
    let name = name
        .iter()
        .map(|text| row(mark(text, Text::Title, Tone::Title)));
    about(name.collect(), session, recent, chapters, home, cx, mark)
}

/// A current wait or turn decision takes precedence over the session history.
fn current_subtitle(session: &Session) -> bool {
    match session.state {
        SessionState::NeedsYou | SessionState::WaitingForUsage { .. } => true,
        SessionState::Done => session.turn_end.is_some(),
        _ => false,
    }
}

/// Adds everything that stands under the title.
fn about(
    mut rows: Vec<Line>,
    session: &Session,
    recent: Option<&Recent>,
    (chapters, at): (&[&Chapter], usize),
    home: &Home,
    cx: &Cx,
    mark: &Mark<'_>,
) -> Vec<Line> {
    let all = usize::from(cx.rows);
    if session.uses_current_settings {
        let note = "No settings were saved for this session. It will use your current settings.";
        rows.extend(
            wrap(note, under(cx), 0)
                .into_iter()
                .map(|line| words(Tone::Text, line)),
        );
    }
    rows.extend(facts(session, home, cx, under(cx)));
    let subtitle = subtitle(session, home, cx, 3, Tone::Text).into_iter();
    let subtitle: Vec<_> = subtitle.map(row).collect();
    // What it waits for goes on now. Its summary is about what it did.
    let (asks, did) = if current_subtitle(session) {
        (subtitle, Vec::new())
    } else {
        (Vec::new(), subtitle)
    };
    let now = now(session, home, cx, asks, !chapters.is_empty());
    let moments = past(session, recent);
    // A final reply can arrive before its turn summary. Show both beside
    // the current chapter even if the client sent no progress updates.
    let finished = at == 0
        && !chapters.is_empty()
        && moments.last().is_some_and(|m| m.kind == MomentKind::Said);
    let compact = finished || activity::summarize(moments);
    let space = if compact { Cx { rows: 8, ..*cx } } else { *cx };
    let about = match chapters {
        [] => did,
        _ => {
            let mut chapter = contents(session, chapters, at, &space, mark);
            if compact
                && at == 0
                && session.state != SessionState::NeedsYou
                && !session.summary.is_empty()
                && (chapters[0].summary.is_empty()
                    || !session.summary.ends_with(&chapters[0].summary))
            {
                chapter.push(Line::heading("", "Latest summary"));
                chapter.extend(
                    start(&session.summary, under(cx), 2)
                        .into_iter()
                        .map(|s| words(Tone::Text, s)),
                );
            }
            chapter
        }
    };
    let mut add = |part: Vec<Line>| {
        if !part.is_empty() {
            rows.push(Line::blank());
            rows.extend(part);
        }
        all.saturating_sub(rows.len() + 1)
    };
    add(now);
    let left = add(about);
    let more = recent.is_some_and(|recent| recent.more);
    if compact {
        add(activity::preview(moments, under(cx), left));
    } else {
        add(record(moments, cx.width, left, more));
    }
    rows.truncate(all);
    while rows.last() == Some(&Line::blank()) {
        rows.pop();
    }
    for row in &mut rows {
        row.key.clone_from(&session.id);
    }
    rows
}

/// What goes on in the session, one thing in each row, and what it `asks`. While it works, there
/// are at least two rows, so nothing below moves when the first or the second thing comes or
/// goes. The chapters have a heading, and `headed` gives these rows one, too.
fn now(session: &Session, home: &Home, cx: &Cx, asks: Vec<Line>, headed: bool) -> Vec<Line> {
    let works = session.state == SessionState::Working;
    let (mut things, mut beside) = doing::each(session, home);
    if works && things.is_empty() {
        things.push(Token::new(Tone::Dim, "Working"));
    }
    let width = cx.width.saturating_sub(2);
    let heading = headed.then(|| {
        let beside = fit::line(Vec::new(), std::mem::take(&mut beside), width);
        Line::heading("", "Now").right(beside.right)
    });
    let rows = things.into_iter().map(|thing| Line {
        indent: 2,
        ..fit::line(vec![thing], std::mem::take(&mut beside), width)
    });
    let mut rows: Vec<_> = rows.chain(asks).collect();
    if works {
        rows.resize(rows.len().max(2), Line::blank());
    }
    if !rows.is_empty() {
        rows.splice(0..0, heading);
    }
    rows
}

/// What a session did, on its ground, in at most `most` rows of a preview. The newest moments
/// are there in full, and the ones before them have a row each. When some have no room, or
/// `more` are on their way, the newest stand at the end, so that older ones move nothing.
pub fn record(moments: &[Moment], width: u16, most: usize, more: bool) -> Vec<Line> {
    let width = usize::from(width).saturating_sub(4);
    let mut free = most.saturating_sub(2);
    let mut parts: Vec<Vec<Line>> = Vec::new();
    let mut first = moments.len();
    while let Some(at) = first.checked_sub(1) {
        let (mut part, mut rest) = told(&moments[at], width);
        // Words have a blank row around them. Steps stand together.
        let next = moments.get(first);
        let apart = next.is_some_and(|next| is_words(next) || is_words(&moments[at]));
        if part.len() + usize::from(rest > 0) + usize::from(apart) > free {
            if !parts.is_empty() || free < 2 {
                break;
            }
            // Even the last one is too long. An agent says first what matters most.
            rest += part.len() - (free - 1);
            part.truncate(free - 1);
        }
        if rest > 0 {
            part.push(match moments[at].kind {
                MomentKind::Said | MomentKind::Update => words(Tone::Dim, missing(rest)),
                _ => step("", Tone::Dim, missing(rest)),
            });
        }
        if apart {
            part.push(Line::blank());
        }
        free -= part.len();
        parts.push(part);
        first = at;
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let before = &moments[first.saturating_sub(free.saturating_sub(1))..first];
    if !before.is_empty() {
        let mut part: Vec<_> = before.iter().map(|m| one_row(m, Tone::Text)).collect();
        part.push(Line::blank());
        parts.push(part);
    }
    let mut rows: Vec<_> = parts.into_iter().rev().flatten().collect();
    let edge = if more || before.len() < first {
        most.saturating_sub(rows.len() + 1)
    } else {
        1
    };
    rows.splice(0..0, std::iter::repeat_n(Line::blank(), edge));
    rows.push(Line::blank());
    on(Ground::Soft, 2, width, rows)
}

/// The summary covers all current watches, including a rerun after a failed check.
pub(crate) fn has_landing_summary(session: &Session) -> bool {
    session.state == SessionState::Done
        && session.turn_end == Some(TurnEnd::Landing)
        && !session.summary.is_empty()
}

/// What a session does: its request, why it waits, or its newest summary.
pub fn doing(session: &Session, home: &Home, cx: &Cx) -> String {
    match session.state {
        SessionState::NeedsYou => {
            let text = need(session, home).map_or(&*session.summary, |need| &need.text);
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        SessionState::WaitingForUsage { until } => match until.filter(|at| *at > cx.now) {
            Some(at) => {
                let at = when(at, cx.now, cx.utc_offset);
                format!("No usage left. It returns {at}.")
            }
            None => "No usage left.".into(),
        },
        SessionState::Done if has_landing_summary(session) => {
            format!("Landing · {}", session.summary)
        }
        SessionState::Done => session.turn_end.map_or_else(
            || summary(session, home).into_owned(),
            |end| end.label().into(),
        ),
        _ => summary(session, home).into_owned(),
    }
}

/// [sessions.live] Only visible rows that need a local summary request words.
pub(crate) fn needs_excerpt(session: &Session) -> bool {
    session.client == Client::OpenCode
        && matches!(session.state, SessionState::Done | SessionState::Closed)
        && session.turn_end.is_none()
        && session.summary.is_empty()
}

fn local_reply<'a>(session: &Session, home: &'a Home) -> Option<&'a str> {
    if !needs_excerpt(session) {
        return None;
    }
    let last = home.recent(&session.id)?.moments.last()?;
    matches!(last.kind, MomentKind::Said | MomentKind::Update).then_some(last.text.as_str())
}

/// [sessions.chapters] Keep the excerpt out of the saved session and search index.
pub(crate) fn summary<'a>(session: &'a Session, home: &Home) -> Cow<'a, str> {
    match local_reply(session, home) {
        Some(text) => Cow::Owned(vapor_core::activity::shorten_message(text)),
        None => Cow::Borrowed(&session.summary),
    }
}

/// The full history can outlive the reader while the preview request travels.
/// Keep an older OpenCode answer out of the current turn's preview.
pub(crate) fn past<'a>(session: &Session, recent: Option<&'a Recent>) -> &'a [Moment] {
    let moments = conversation(session, recent);
    if session.client == Client::OpenCode
        && let Some(at) = moments.iter().rposition(|m| m.kind == MomentKind::Asked)
    {
        return &moments[at..];
    }
    moments
}

/// A finished step can have no output. Only the open step at the end can be waiting for leave.
pub(crate) fn conversation<'a>(session: &Session, recent: Option<&'a Recent>) -> &'a [Moment] {
    let moments = recent.map_or(&[][..], |recent| &recent.moments[..]);
    match moments.split_last() {
        Some((last, before))
            if session.state == SessionState::NeedsYou
                && last.open
                && last.kind != MomentKind::Agent =>
        {
            before
        }
        _ => moments,
    }
}

/// What the agent said last, in at most `most` rows, and the moments for the record below it.
/// Words that stand here in full aren't in the record a second time.
pub fn last_words(moments: &[Moment], width: usize, most: usize) -> (Vec<Line>, Cow<'_, [Moment]>) {
    let Some(at) = moments
        .iter()
        .rposition(|m| matches!(m.kind, MomentKind::Said | MomentKind::Update))
    else {
        return (Vec::new(), moments.into());
    };
    // All of it counts here, also what comes after a long link.
    let whole = start(&plain(&moments[at].text), width, most + 1).len() <= most;
    let rest = match (whole, &moments[..at], &moments[at + 1..]) {
        (false, ..) => moments.into(),
        (true, before, []) => before.into(),
        (true, before, since) => [before, since].concat().into(),
    };
    let rows = said(&moments[at], width, most).into_iter();
    (rows.map(|row| words(Tone::Text, row)).collect(), rest)
}

// ---- Rows ----

fn open(session: &Session) -> Tap {
    Tap(format!("open {}", session.id))
}

/// The sign before a session, the same in every list. The last row of the screen writes it out.
pub(crate) fn sign(session: &Session, home: &Home) -> Piece {
    sign_with(session, home, home.live(&session.id))
}

pub(crate) fn sign_with(session: &Session, home: &Home, live: &[Live]) -> Piece {
    let (tone, sign) = match session.state {
        // The sign of its request, as in the queue. Without one it stays amber, because red is
        // for a high risk.
        SessionState::NeedsYou => match need(session, home) {
            Some(need) => return queue::sign(need),
            None => (Tone::Caution, "!"),
        },
        _ if session.finished() => (Tone::Good, "✓"),
        // As a closed one, it goes on where it was.
        _ if session.cut_off => (Tone::Low, "↺"),
        SessionState::Closed => (Tone::Dim, "↺"),
        SessionState::Working => {
            let output = reported(session, live).1;
            let spinner = crate::motion::Spinner::new(session.client, session.family, output);
            (Tone::Spin(spinner), "●")
        }
        SessionState::WaitingForUsage { .. } => (Tone::Dim, "%"),
        SessionState::Done => match session.turn_end {
            Some(end) => handoff(end),
            None if unseen(session, home) => (Tone::Good, "○"),
            None => (Tone::Done, "○"),
        },
    };
    Piece::new(tone, sign)
}

/// Keep the label and its one-cell form in the same color.
pub(crate) fn handoff(end: TurnEnd) -> (Tone, &'static str) {
    match end {
        TurnEnd::Checking => (Tone::Flow, "◌"),
        TurnEnd::Input => (Tone::Caution, "↵"),
        TurnEnd::Landing => (Tone::Flow, "↗"),
    }
}

/// A turn awaits review.
fn unseen(session: &Session, home: &Home) -> bool {
    let review =
        |need: &Need| need.kind == NeedKind::Review && need.session.as_ref() == Some(&session.id);
    home.needs.iter().any(review)
}

fn title(session: &Session, name: Vec<Piece>, home: &Home, cx: &Cx) -> Line {
    let mut left = vec![sign(session, home), Piece::new(Tone::Text, " ")];
    left.extend(name);
    let (tone, when) = updated(session, home.live(&session.id), cx);
    Line::new("", left).right(vec![Piece::new(tone, when)])
}

/// Hash the full name so a resize or a change of parent keeps its color.
pub(crate) fn project_color(name: &str) -> Tone {
    let hash = name.to_lowercase().bytes().fold(2166136261_u32, |h, byte| {
        (h ^ u32::from(byte)).wrapping_mul(16777619)
    });
    Tone::Project((hash ^ (hash >> 16)) as u8)
}

pub(crate) fn project(name: &str, limit: usize) -> (Tone, String) {
    (project_color(name), middle(name, limit))
}

fn middle(name: &str, limit: usize) -> String {
    if name.width() > limit {
        let (head, tail) = find::ends(name, limit);
        format!("{}…{}", &name[..head], &name[tail..])
    } else {
        name.to_owned()
    }
}

/// Activity advances the visible age without moving a row, even in time
/// order. Don't carry reports across a stop or a new working interval.
pub(crate) fn reported(session: &Session, live: &[Live]) -> (Secs, u64) {
    if session.state == SessionState::Working {
        for item in live {
            if let Live::Output { at, count } = item
                && *at >= session.updated
            {
                return (*at, *count);
            }
        }
    }
    (session.updated, 0)
}

/// Let recent changes stand out without borrowing a status color.
pub(crate) fn updated(session: &Session, live: &[Live], cx: &Cx) -> (Tone, String) {
    if session.finished() {
        return (Tone::Good, "Done".into());
    }
    if session.state == SessionState::Done && session.turn_end == Some(TurnEnd::Landing) {
        return (Tone::Flow, "Landing".into());
    }
    let at = reported(session, live).0;
    if session.state == SessionState::Closed {
        return (Tone::Dim, time(at, cx.now, cx.utc_offset));
    }
    let tone = if cx.now.saturating_sub(at) < 300 {
        Tone::Text
    } else {
        Tone::Dim
    };
    (tone, age(cx.now, at))
}

/// Cells for words under the title.
fn under(cx: &Cx) -> usize {
    usize::from(cx.width).saturating_sub(2)
}

/// A row under the title. It starts where the title does.
pub(crate) fn row(pieces: Vec<Piece>) -> Line {
    Line {
        indent: 2,
        ..Line::new("", pieces)
    }
}

fn words(tone: Tone, text: impl Into<String>) -> Line {
    row(vec![Piece::new(tone, text)])
}

/// A row with something in the column of the verbs.
fn step(verb: &str, tone: Tone, text: impl Into<String>) -> Line {
    let mut row = words(tone, text);
    let verb = Piece::new(Tone::Dim, format!("{verb:VERB$}"));
    row.left.insert(0, verb);
    row
}

/// Puts rows on a ground. Its last `edge` cells stay free, and the words have `room`.
fn on(ground: Ground, edge: usize, room: usize, mut rows: Vec<Line>) -> Vec<Line> {
    for row in &mut rows {
        row.ground = ground;
        if !row.right.is_empty() {
            row.right.push(Piece::new(Tone::Dim, " ".repeat(edge)));
            continue;
        }
        let used: usize = row.left.iter().rev().skip(1).map(Piece::width).sum();
        if let Some(Piece::Text { text, .. }) = row.left.last_mut() {
            *text = cut(text, room.saturating_sub(used));
        }
    }
    rows
}

/// The rows under a title. A command keeps its lines, and one that is too long goes on further
/// in, as in the queue.
pub(crate) fn subtitle(
    session: &Session,
    home: &Home,
    cx: &Cx,
    most: usize,
    tone: Tone,
) -> Vec<Vec<Piece>> {
    let need = need(session, home).filter(|need| need.kind == NeedKind::Permission);
    let rows = match need {
        Some(need) if session.state == SessionState::NeedsYou => {
            begin(&need.text, under(cx), most, 4)
        }
        _ => start(&doing(session, home, cx), under(cx), most),
    };
    let tone = match (session.state, session.turn_end) {
        (SessionState::Done, Some(end)) => handoff(end).0,
        _ => tone,
    };
    rows.into_iter()
        .map(|row| vec![Piece::new(tone, row)])
        .collect()
}

/// The request that stops a session.
pub(crate) fn need<'a>(session: &Session, home: &'a Home) -> Option<&'a Need> {
    let own = |need: &&Need| need.session.as_ref() == Some(&session.id) && queue::stops(need);
    home.needs.iter().find(own)
}

/// The first rows of a text, without the blank ones. The last ends in `…` when more follows.
pub(crate) fn start(text: &str, width: usize, most: usize) -> Vec<String> {
    begin(text, width, most, 0)
}

/// The same, where a row that continues the one above starts with `hang` spaces.
fn begin(text: &str, width: usize, most: usize, hang: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for paragraph in text.lines().filter(|line| !line.trim().is_empty()) {
        // An agent can write a page without a break, and nobody sees more of it than this. A
        // letter with marks takes one cell and has up to four characters.
        let near: String = paragraph.chars().take(4 * width * (most + 1)).collect();
        for row in wrap(&near, width, hang) {
            if rows.len() == most {
                if let Some(last) = rows.last_mut() {
                    *last = cut(&format!("{last}…"), width);
                }
                return rows;
            }
            rows.push(row);
        }
    }
    rows
}

/// An agent writes Markdown. This leaves out the signs around bold words and code, before a
/// heading, around the cells of a table, and at the ends of a block of code, the address of a
/// link, and lines that only draw a line.
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut block = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            block = !block;
            continue;
        }
        let drawn = line.contains("--") && line.chars().all(|c| "|-: ".contains(c));
        let second = line.trim().is_empty() && (out.is_empty() || out.ends_with("\n\n"));
        if block {
            out.push_str(line);
        } else if drawn || second {
            continue;
        } else {
            let heading = line.trim_start_matches('#').strip_prefix(' ');
            let heading = heading.filter(|_| line.starts_with('#'));
            unmark(&cells(heading.unwrap_or(line)), &mut out);
        }
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

/// The words in a row of a table, or the line as it is.
fn cells(line: &str) -> Cow<'_, str> {
    let row = line.trim().strip_prefix('|');
    let Some(row) = row.and_then(|row| row.strip_suffix('|')) else {
        return line.into();
    };
    let cells = row.split('|').map(str::trim);
    let cells: Vec<_> = cells.filter(|cell| !cell.is_empty()).collect();
    cells.join("   ").into()
}

/// The words of the link that `text` starts with, and what follows it.
fn link(text: &str) -> Option<(&str, &str)> {
    let (words, rest) = text.strip_prefix('[')?.split_once("](")?;
    let (address, rest) = rest.split_once(')')?;
    let link = !words.contains(['[', ']']) && !address.contains(char::is_whitespace);
    link.then_some((words, rest))
}

/// Adds a line without the signs around bold words and code, and without the addresses of
/// its links.
fn unmark(line: &str, out: &mut String) {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let (mut code, mut before) = (false, None);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let bold = rest.strip_prefix("**").filter(|tail| {
            // `src/**/*.rs` and `2**3` have two stars, too.
            let after = tail.chars().next();
            let path = [before, after].contains(&Some('/'));
            let inside = word(before) && word(after) || space(before) && space(after);
            !code && !path && !inside
        });
        if let Some(tail) = bold {
            (rest, before) = (tail, Some('*'));
            continue;
        }
        // `handlers[0](event)` is no link.
        if let Some((words, tail)) = link(rest).filter(|_| !code && !word(before)) {
            unmark(words, out);
            (rest, before) = (tail, Some(')'));
            continue;
        }
        if c == '`' {
            code = !code;
        } else {
            out.push(c);
        }
        (rest, before) = (&rest[c.len_utf8()..], Some(c));
    }
}

// ---- Moments ----

const fn verb(moment: &Moment) -> &'static str {
    match moment.kind {
        MomentKind::Asked => "You",
        MomentKind::Said | MomentKind::Update => "",
        MomentKind::ReasoningSummary => "Thinking",
        MomentKind::Agent if moment.open => "Working",
        MomentKind::Agent => "Agent",
        MomentKind::Ran if moment.open => "Running",
        MomentKind::Ran => "Ran",
        MomentKind::Read => "Read",
        MomentKind::Edited if moment.open => "Editing",
        MomentKind::Edited => "Edited",
        MomentKind::Used => "Used",
    }
}

/// What stands at the right of a step: that it failed, or how many lines an edit changed, such
/// as `+10  -2`. No client says which line of an output names the reason, so none of them has
/// a color of its own.
fn outcome(moment: &Moment, failed: Tone) -> Vec<Piece> {
    if moment.lines.iter().any(|l| l.kind == LineKind::Failed) {
        return vec![Piece::new(failed, "failed")];
    }
    let counts = [('+', moment.added), ('-', moment.removed)].into_iter();
    let counts = counts.filter_map(|(sign, lines)| Some((sign, lines.filter(|n| *n > 0)?)));
    let counts: Vec<_> = counts.map(|(sign, n)| format!("{sign}{n}")).collect();
    if counts.is_empty() {
        return Vec::new();
    }
    vec![Piece::new(Tone::Dim, counts.join("  "))]
}

/// A client may block a call without ever asking the person.
/// Older daemons put the failure under an Edited row.
fn skipped_tool(moment: &Moment) -> Option<(&'static str, &str)> {
    if moment.kind == MomentKind::Edited {
        let failed = moment
            .lines
            .iter()
            .any(|line| line.kind == LineKind::Failed);
        return failed.then_some(("Didn't edit", moment.text.as_str()));
    }
    let [line] = moment.lines.as_slice() else {
        return None;
    };
    if moment.kind != MomentKind::Used
        || line.kind != LineKind::Failed
        || !matches!(line.text.as_str(), "refused" | "failed")
    {
        return None;
    }
    match moment.text.split_once(' ')? {
        ("Edit", target) => Some(("Didn't edit", target)),
        ("Command", target) => Some(("Didn't run", target)),
        _ => None,
    }
}

#[test]
fn a_refused_or_failed_tool_names_the_target_in_the_tile_and_preview() {
    use MomentKind::{Edited, Used};
    let edit = "Didn't edit src/parse.rs";
    let run = "Didn't run make deploy";
    for (kind, text, reason, expected) in [
        (Used, "Edit src/parse.rs", "refused", edit),
        (Used, "Edit src/parse.rs", "failed", edit),
        (Edited, "src/parse.rs", "Read only", edit),
        (Used, "Command make deploy", "refused", run),
        (Used, "Command make deploy", "failed", run),
    ] {
        let moments = [Moment {
            at: 0,
            kind,
            open: false,
            text: text.into(),
            lines: vec![vapor_proto::home::MomentLine {
                kind: LineKind::Failed,
                text: reason.into(),
            }],
            added: None,
            removed: None,
        }];
        for width in [40, 60, 80] {
            let tile = gist(&moments, usize::from(width) - 3, 3, 4, Tone::Dim);
            let preview = record(&moments, width, 6, false);
            assert_eq!(tile.len(), 1);
            assert_eq!(tile[0].text(), expected);
            assert_eq!(preview.len(), 3);
            assert_eq!(preview[1].text(), expected);
        }
    }
}

/// A moment in one row.
fn one_row(moment: &Moment, ink: Tone) -> Line {
    if let Some((verb, target)) = skipped_tool(moment) {
        let target = target.lines().next().unwrap_or_default();
        return words(ink, format!("{verb} {target}"));
    }
    let mut lines = moment.text.lines();
    let mut text = lines.next().unwrap_or_default().to_owned();
    if lines.next().is_some() {
        text.push('…');
    }
    if matches!(moment.kind, MomentKind::Said | MomentKind::Update) {
        return words(ink, plain(&text));
    }
    // Among many tiles, red is for the ones that need someone.
    step(verb(moment), ink, text).right(outcome(moment, Tone::Dim))
}

/// The first rows of what an agent said.
fn said(moment: &Moment, width: usize, most: usize) -> Vec<String> {
    // An agent can write pages, and a tile is drawn often. Nobody sees more of them than this.
    let near = moment.text.chars().take(4 * width * most);
    start(&plain(&near.collect::<String>()), width, most)
}

/// What a session said last, in at most `most` rows, and a row for each thing it did since. The
/// last of them also has the newest line that came back.
fn gist(moments: &[Moment], width: usize, most: usize, height: usize, ink: Tone) -> Vec<Line> {
    if activity::summarize(moments) {
        return activity::tile(moments, width, height, ink);
    }
    let last = moments
        .iter()
        .rposition(|m| matches!(m.kind, MomentKind::Said | MomentKind::Update));
    let text = last.map(|at| said(&moments[at], width, most.min(height)));
    let text = text.unwrap_or_default().into_iter();
    let mut rows: Vec<_> = text.map(|row| words(ink, row)).collect();
    let gap = usize::from(!rows.is_empty());
    let since = &moments[last.map_or(0, |at| at + 1)..];
    let free = height.saturating_sub(rows.len() + gap);
    let newest = since
        .last()
        .filter(|m| free > 1 && skipped_tool(m).is_none())
        .and_then(|m| m.lines.last())
        .filter(|line| matches!(line.kind, LineKind::Plain | LineKind::Failed));
    let steps = since.len().min(free - usize::from(newest.is_some()));
    if steps > 0 {
        rows.extend(std::iter::repeat_n(Line::blank(), gap));
        let steps = &since[since.len() - steps..];
        rows.extend(steps.iter().map(|m| one_row(m, ink)));
        rows.extend(newest.map(|line| step("", Tone::Dim, line.text.trim())));
    }
    rows
}

/// A moment with everything that came back, and how many lines of an edit didn't come.
fn told(moment: &Moment, width: usize) -> (Vec<Line>, usize) {
    if let Some((verb, target)) = skipped_tool(moment) {
        let rows = start(&format!("{verb} {target}"), width, LONG);
        return (
            rows.into_iter().map(|row| words(Tone::Text, row)).collect(),
            0,
        );
    }
    if matches!(moment.kind, MomentKind::Said | MomentKind::Update) {
        let mut rows = Vec::new();
        // Keep a model hint in the reader. It cannot interrupt work or add a reply action.
        if moment.kind == MomentKind::Said
            && let Some(ask) = vapor_core::question::possible(&moment.text)
        {
            rows.push(words(
                Tone::Dim,
                cut(&format!("Possible question · {ask}"), width),
            ));
        }
        rows.extend(
            wrap(&plain(&moment.text), width, 0)
                .into_iter()
                .map(|row| words(Tone::Text, row)),
        );
        return (rows, 0);
    }
    let hang = if moment.kind == MomentKind::Ran { 4 } else { 0 };
    let outcome = outcome(moment, Tone::Removed);
    let beside: usize = outcome.iter().map(|piece| piece.width() + 2).sum();
    let room = width.saturating_sub(VERB);
    let text = wrap(&moment.text, room - beside.min(room / 2), hang);
    let more = text.len().saturating_sub(LONG);
    let mut verb = verb(moment);
    let mut rows = Vec::new();
    for row in text.into_iter().take(LONG) {
        rows.push(step(std::mem::take(&mut verb), Tone::Text, row));
    }
    rows[0].right = outcome;
    if more > 0 {
        rows.push(step("", Tone::Dim, missing(more)));
    }
    let edit = moment.kind == MomentKind::Edited;
    let lines = moment.lines.iter();
    let lines: Vec<_> = lines
        .map(|line| (line.kind, line.text.replace('\t', "    ")))
        .collect();
    // The space that all changed lines start with is only their place in the file.
    let full = lines
        .iter()
        .filter(|(_, text)| edit && !text.trim().is_empty());
    let deep = full.map(|(_, text)| text.len() - text.trim_start_matches(' ').len());
    let deep = deep.min().unwrap_or(0);
    for (kind, text) in &lines {
        let (sign, tone) = match kind {
            LineKind::Added => ("+ ", Tone::Added),
            LineKind::Removed => ("- ", Tone::Removed),
            LineKind::Plain if edit => ("  ", Tone::Dim),
            LineKind::Plain | LineKind::Failed => ("", Tone::Dim),
        };
        let text = text.get(deep..).unwrap_or_default();
        rows.push(step("", tone, format!("{sign}{text}")));
    }
    if !edit {
        return (rows, 0);
    }
    // The daemon sends the first lines of a long edit, and the counts of all of them.
    let all = moment.added.unwrap_or(0) as usize + moment.removed.unwrap_or(0) as usize;
    let came = lines.iter().filter(|(kind, _)| *kind != LineKind::Plain);
    (rows, all.saturating_sub(came.count()))
}

/// What stands under the first rows of something long.
fn missing(rows: usize) -> String {
    match rows {
        1 => "1 more line".into(),
        _ => format!("{rows} more lines"),
    }
}

/// Somebody wrote it. Everything else is a step.
fn is_words(moment: &Moment) -> bool {
    matches!(
        moment.kind,
        MomentKind::Asked | MomentKind::Said | MomentKind::Update | MomentKind::ReasoningSummary
    )
}

// ---- Above the record, in the preview ----

pub(crate) fn client_mark(client: Client) -> Token {
    Token::of(Piece::Mark(view::Mark::Client(client)))
}

/// [sessions.options] The footer can expand the release that the card shortens.
pub(crate) fn identity(session: &Session, home: &Home, cx: &Cx) -> Vec<Token> {
    identity_words(session, home, cx, false)
}

fn identity_words(session: &Session, home: &Home, cx: &Cx, footer: bool) -> Vec<Token> {
    let [mark, login] = login(session, home, cx);
    if session.family.is_none()
        && session
            .launch
            .as_ref()
            .is_none_or(|run| run.model.is_empty())
    {
        return vec![mark, login];
    }
    let compact = model(session, home);
    let label = match footer.then(|| model_label(session, home, true)) {
        Some(full) if full != compact => Token::new(Tone::Dim, full).or(1, compact),
        _ => Token::new(Tone::Dim, compact),
    };
    let short = ultra(session).or_else(|| session.family.map(Family::name));
    let label = match short {
        Some(short) => label.or(4, short),
        None => label,
    };
    vec![mark, login, label.or(7, "")]
}

pub(crate) fn branch(session: &Session) -> Vec<Token> {
    let Some(branch) = session.branch.as_deref().filter(|b| !b.is_empty()) else {
        return Vec::new();
    };
    let mut word = Token::new(Tone::Dim, branch);
    if branch.width() > 14 {
        word = word.or(1, middle(branch, 14));
    }
    vec![word.or(2, "")]
}

/// Compare the running release to the newest one, even when its logins are full.
/// The fourth component dates a snapshot of the same release.
fn older(home: &Home, family: Family, version: &[u32]) -> bool {
    let Some(model) = picker::find(home, family) else {
        return false;
    };
    let latest = model.newest.as_deref().or(model.release.as_deref());
    let Some((other, newest)) = latest.and_then(|id| choice::release_for(family.client(), id))
    else {
        return false;
    };
    other == family && !version.is_empty() && newest.iter().take(3).gt(version.iter().take(3))
}

/// Antigravity includes effort in the native ID, such as `gemini-4-neon-xhigh`.
fn native_release(client: Client, id: &str) -> Option<(Family, Vec<u32>, Option<Effort>)> {
    let mut base = id;
    let mut effort = None;
    if client == Client::Antigravity
        && let Some((model, suffix)) = id.rsplit_once('-')
        && let Some(level) = Effort::ALL.into_iter().find(|e| e.name() == suffix)
    {
        base = model;
        effort = Some(level);
    }
    let (family, version) = choice::release_for(client, base)?;
    Some((family, version, effort))
}

fn model_label(session: &Session, home: &Home, footer: bool) -> String {
    let mut effort = session.effort;
    let id = session.launch.as_ref().map(|run| run.model.as_str());
    let mut name = match id.filter(|id| !id.is_empty()) {
        None => session
            .family
            .map_or(session.client.name(), Family::name)
            .to_owned(),
        Some(id) => match native_release(session.client, id) {
            Some((family, version, encoded)) => {
                effort = effort.or(encoded);
                let mut name = family.name().to_owned();
                if (footer || older(home, family, &version))
                    && let Some(number) = picker::version_number(version)
                {
                    name.push(' ');
                    name.push_str(&number);
                }
                name
            }
            // Preserve custom names and unrecognized variants, including their suffixes.
            None => picker::models(home)
                .find(|m| m.release.as_deref() == Some(id))
                .and_then(|m| m.name.clone())
                .unwrap_or_else(|| id.to_owned()),
        },
    };
    if footer && session.client == Client::Claude && session.ultra {
        // Claude reports the underlying effort and the switch separately.
        name.push_str(&ends::level_in_words(effort, true));
    } else if let Some(level) = ultra(session).or_else(|| effort.map(Effort::name)) {
        name.push(' ');
        name.push_str(level);
    }
    name
}

pub(crate) fn model(session: &Session, home: &Home) -> String {
    model_label(session, home, false)
}

/// Keep Ultra visible longer than the family because it changes the cost.
pub(crate) fn model_word(session: &Session, home: &Home) -> Token {
    let word = Token::new(Tone::Dim, model(session, home));
    if let Some(level) = ultra(session) {
        word.or(2, level).or(5, "")
    } else {
        let family = session.family.map_or(session.client.name(), Family::name);
        word.or(2, family).or(4, "")
    }
}

pub(crate) fn ultra(session: &Session) -> Option<&'static str> {
    ends::apart(session.effort, session.ultra)
        .1
        .then_some(Effort::Ultra.name())
}

/// A client in three letters, for rows that have room for no more.
pub(crate) const fn brief(client: Client) -> &'static str {
    match client {
        Client::Claude => "Cld",
        Client::Codex => "Cdx",
        Client::Antigravity => "Agy",
        Client::OpenCode => "Opn",
    }
}

fn login_of<'a>(session: &Session, home: &'a Home) -> Option<&'a Login> {
    let mut logins = home.usage.logins.iter();
    logins.find(|login| session.login.as_ref() == Some(&login.id))
}

/// Who runs a session, for the right end of its row.
pub(crate) fn login(session: &Session, home: &Home, cx: &Cx) -> [Token; 2] {
    account(session.client, login_of(session, home), cx)
}

/// A client and a login in a few letters, such as `Cld·ann`. Where the terminal shows pictures,
/// the client's mark stands before `ann`.
pub(crate) fn account(client: Client, login: Option<&Login>, cx: &Cx) -> [Token; 2] {
    let code = login.map(ends::code);
    let mark = cx.pictures.then(|| client_mark(client));
    let word = |text: String| Token::new(Tone::Dim, text);
    match (mark, code) {
        (Some(mark), Some(code)) => [mark.or(3, ""), word(code).gap(" ").or(6, "")],
        (Some(mark), None) => [mark.or(6, ""), Token::none()],
        (None, Some(code)) => {
            let word = word([brief(client), "·", &code].concat());
            [Token::none(), word.or(3, code).or(6, "")]
        }
        (None, None) => [Token::none(), word(brief(client).into()).or(6, "")],
    }
}

/// Lowercase only the leading character so proper nouns keep their casing.
fn lower_first(text: String) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return text;
    };
    let mut out = String::with_capacity(text.len());
    out.extend(first.to_lowercase());
    out.push_str(chars.as_str());
    out
}

/// Everything that the row of a session shortens, written out for the last row of the screen.
pub(crate) fn in_full(session: &Session, home: &Home, cx: &Cx) -> Vec<Token> {
    let at = |at: Secs| when(at, cx.now, cx.utc_offset);
    let changing = doing::changing_in(home.live(&session.id), home).map(lower_first);
    let is_changing = changing.is_some();
    let state = changing.unwrap_or_else(|| match session.state {
        SessionState::NeedsYou => need(session, home).map_or_else(
            || "needs you".into(),
            |need| queue::called(need).to_lowercase(),
        ),
        _ if session.finished() => format!("done {}", time(session.updated, cx.now, cx.utc_offset)),
        _ if session.cut_off => "interrupted".into(),
        SessionState::Working => "working".into(),
        SessionState::WaitingForUsage { until } => match until.filter(|until| *until > cx.now) {
            Some(until) => format!("waits for usage until {}", at(until)),
            None => "waits for usage".into(),
        },
        SessionState::Done => match session.turn_end {
            Some(end) => end.label().to_lowercase(),
            None if unseen(session, home) => "idle, not looked at".into(),
            None => "idle".into(),
        },
        SessionState::Closed => {
            format!("closed {}", time(session.updated, cx.now, cx.utc_offset))
        }
    });
    // Keep live session changes ahead of login, model, and long Enter wording in narrow views.
    let state = Token::new(Tone::Dim, state).or(if is_changing { 10 } else { 2 }, "");
    let mut words = vec![state];
    words.extend(identity_words(session, home, cx, true));
    if let Some(branch) = &session.branch {
        words.push(Token::new(Tone::Dim, branch).or(1, ""));
    }
    words
}

/// A folder as a person writes it, with `~` for their own.
pub(crate) fn folder(path: &str) -> String {
    let home = vapor_os::paths::local_client_home();
    short(path, home.as_deref().and_then(Path::to_str))
}

/// What runs the session and how much usage it has left.
pub(crate) fn facts(session: &Session, home: &Home, cx: &Cx, width: usize) -> Vec<Line> {
    let login = login_of(session, home);
    let limit = |only: Option<Family>| {
        let limits = login?.windows.iter().filter(|limit| limit.only == only);
        limits.min_by_key(|limit| limit.left)
    };
    let mut left = identity(session, home, cx);
    if let Some(limit) = limit(None) {
        left.push(
            Token::new(Tone::Dim, format!("{}% left", limit.left))
                .or(2, format!("{}%", limit.left))
                .or(4, ""),
        );
    }
    let line = fit::line(left, branch(session), width as u16);
    let mut rows = vec![Line { indent: 2, ..line }];
    // A model can have a week of its own, and that can end before the login's does.
    if let Some(own) = session.family.and_then(|family| limit(Some(family))) {
        rows.push(words(Tone::Dim, format!("{} {}% left", own.name, own.left)));
    }
    rows
}

/// Short facts, three cells apart, in as few rows as fit. None of them breaks in two.
pub(crate) fn in_rows(facts: impl IntoIterator<Item = String>, width: usize) -> Vec<Line> {
    let mut rows: Vec<String> = Vec::new();
    for fact in facts {
        match rows.last_mut() {
            Some(row) if row.width() + 3 + fact.width() <= width => {
                row.push_str("   ");
                row.push_str(&fact);
            }
            _ => rows.push(fact),
        }
    }
    rows.into_iter().map(|row| words(Tone::Dim, row)).collect()
}

/// When something happened: `3:09pm` today, `Tue` in the six days before, and `3 Dec` earlier.
pub(crate) fn time(at: Secs, now: Secs, utc_offset: i32) -> String {
    const DAY: i64 = 86_400;
    // The first day of the clock was a Thursday.
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let wall = |at: Secs| at.cast_signed().saturating_add(i64::from(utc_offset));
    let date = wall(at).div_euclid(DAY);
    match wall(now).div_euclid(DAY) - date {
        0 => {}
        1..=6 => return DAYS[date.rem_euclid(7) as usize].into(),
        _ => return day(at, utc_offset),
    }
    let minutes = wall(at).rem_euclid(DAY) / 60;
    let half = if minutes < 720 { "am" } else { "pm" };
    let hour = (minutes / 60 + 11) % 12 + 1;
    format!("{hour}:{:02}{half}", minutes % 60)
}

/// The chapters, in about a third of the preview. The record needs the rest. When this one has
/// no room among the newest, the rows start with it. The heading leads to all of them, which
/// the list beside the preview has.
fn contents(
    session: &Session,
    chapters: &[&Chapter],
    at: usize,
    cx: &Cx,
    mark: &Mark<'_>,
) -> Vec<Line> {
    let (mut rows, mut shown) = newest(chapters, cx, mark);
    if (shown..chapters.len()).contains(&at) {
        (rows, shown) = newest(&chapters[at..], cx, mark);
    }
    let mut heading = Line::heading("", "Chapters");
    let count = format!(" · {}", chapters[0].number);
    heading.left.push(Piece::new(Tone::Dim, count));
    if shown < chapters.len() && !cx.tiles {
        let all = Piece::tap(Tone::Dim, "→ all", format!("chapters {}", session.id));
        heading.right.push(all);
    }
    rows.insert(0, heading);
    rows
}

/// As many chapters as there is room for, and how many those are.
fn newest(chapters: &[&Chapter], cx: &Cx, mark: &Mark<'_>) -> (Vec<Line>, usize) {
    let most = usize::from(cx.rows / 3);
    let last = chapters.first().map(|chapter| chapter.number);
    let digits = last.unwrap_or_default().to_string().len();
    let mut rows = Vec::new();
    for (i, chapter) in chapters.iter().enumerate() {
        let number = format!("{:>digits$}  ", chapter.number);
        let mut title = row(mark(&chapter.title, Text::Title, Tone::Text));
        title.left.insert(0, Piece::new(Tone::Dim, number));
        title.right = vec![Piece::new(Tone::Dim, age(cx.now, chapter.at))];
        // The first one is what the session works on.
        let tone = if i == 0 { Tone::Text } else { Tone::Dim };
        let summary = start(&chapter.summary, under(cx).saturating_sub(digits + 2), 3);
        if i > 0 && rows.len() + 1 + summary.len() > most {
            return (rows, i);
        }
        rows.push(title);
        rows.extend(summary.iter().map(|text| Line {
            indent: (digits + 4) as u16,
            ..row(mark(text, Text::Summary, tone))
        }));
    }
    (rows, chapters.len())
}

#[cfg(test)]
#[path = "tiles_tests.rs"]
mod tests;
