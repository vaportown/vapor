// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The count of missions, and the list it opens. In a pane with rows to spare, every mission
//! stands under the count with its manager's last word.
//!
//! The list reads like the session list, and it only looks. Enter opens the mission's chat,
//! which is where the person changes it. Right shows its brief, its workers, the newest lines
//! of its log, and the few things that can be done from here.
//!
//! The preview tells the whole story: the brief, the manager's last word, what each worker
//! does, and the log.

use crate::tiles;
use crate::view::{
    CellWidth, Code, Cx, Did, From, Key, Line, Part, Piece, Stick, Tap, Then, Tone, age, cut, wrap,
};
use vapor_core::usage_outlook::{until, when};
use vapor_proto::home::{
    Home, HomeReply, HomeRequest, LogLine, Mission, MissionAct, MissionState, Place, Secs, Session,
    SessionState,
};

/// From this width on, a mission has room for what it does and for its next check.
const ROOMY: u16 = 52;
/// Rows of a mission under the count of the closed list: an empty one, its title, and the
/// manager's last word. Then without the empty one, and at last its title alone.
const FORMS: [usize; 3] = [3, 2, 1];
/// A longer line is hard to read.
const LONGEST: usize = 80;
/// Rows of the brief and entries of the log in the list. The preview has more of both.
const BRIEF: usize = 3;
const NEWEST: usize = 6;

/// Rows in the preview for the only worker, and for each of several. All of them together get
/// half of the column at most, so that the log stays in view.
const WORKER: (u16, u16) = (20, 14);
/// Cells before the words of the log, and those of them for who wrote it.
const LOG: u16 = 21;
const NAME: usize = 10;
/// Rows of one entry of the log.
const ENTRY: usize = 6;

#[derive(Debug, Default)]
pub struct Missions {
    open: bool,
    /// The row with the highlight, and where it was, in case the row goes away.
    at: Row,
    index: usize,
    /// Shows more of the mission that has the highlight.
    more: bool,
    /// Which of its actions is highlighted.
    action: usize,
    /// Shows the archived missions.
    archived: bool,
}

/// A row that can have the highlight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Row {
    #[default]
    Count,
    Mission(String),
    /// A worker's session, under its mission.
    Worker(String, String),
    /// The heading that shows and hides the archived missions.
    Archived,
}

/// What the person can do with a mission from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Open,
    Set(MissionAct),
}

impl Action {
    const fn word(self) -> &'static str {
        match self {
            Self::Open => " Open ",
            Self::Set(MissionAct::Pause) => " Pause ",
            // Opening an archived mission brings it back paused, and this one lets it go on.
            Self::Set(MissionAct::Resume | MissionAct::Reopen) => " Resume ",
            Self::Set(MissionAct::Archive) => " Archive ",
            Self::Set(MissionAct::CheckNow) => " Check now ",
        }
    }

    const fn of(state: MissionState) -> &'static [Self] {
        match state {
            MissionState::Archived => &[Self::Open, Self::Set(MissionAct::Reopen)],
            MissionState::Paused => &[
                Self::Open,
                Self::Set(MissionAct::Resume),
                Self::Set(MissionAct::Archive),
            ],
            _ => &[
                Self::Open,
                Self::Set(MissionAct::Pause),
                Self::Set(MissionAct::Archive),
            ],
        }
    }
}

/// Missions in the order of Rex's group of missions. Those without a pane come last.
fn in_order(home: &Home, archived: bool) -> Vec<&Mission> {
    let place = |m: &Mission| match m.chat.as_deref().and_then(|c| home.session(c)) {
        Some(Session {
            place: Place::Rex { group, order, .. },
            ..
        }) => (home.groups.iter().position(|g| g.id == *group), *order),
        _ => (None, 0),
    };
    let mut missions: Vec<_> = home
        .missions
        .iter()
        .filter(|m| (m.state == MissionState::Archived) == archived)
        .collect();
    missions.sort_by_cached_key(|m| {
        let (group, order) = place(m);
        (
            group.is_none(),
            group,
            order,
            m.title.to_lowercase(),
            m.id.clone(),
        )
    });
    missions
}

/// The first form in which the pane has room for every mission under the count of the closed
/// list. That depends on how many there are and never on what they say, so nothing moves by
/// itself.
fn form(home: &Home, cx: &Cx) -> Option<usize> {
    let missions = home.missions.iter();
    let missions = missions.filter(|m| m.state != MissionState::Archived);
    let (missions, room) = (missions.count(), usize::from(cx.room?));
    // Where the missions stand close together, an empty row parts them from the count.
    let rows = |each: usize| 1 + usize::from(each < FORMS[0]) + each * missions;
    FORMS.into_iter().find(|each| rows(*each) <= room)
}

/// For a week after the last archive, the count still opens the list.
fn count(home: &Home, now: Secs) -> Option<Piece> {
    let (mut active, mut paused) = (0, 0);
    let mut recent = false;
    for mission in &home.missions {
        match mission.state {
            MissionState::Archived => recent |= now.saturating_sub(mission.updated) < 7 * 86_400,
            MissionState::Paused => paused += 1,
            _ => active += 1,
        }
    }
    let noun = |n| if n == 1 { "mission" } else { "missions" };
    let text = match (active, paused) {
        (0, 0) => {
            let n = home.missions.len();
            return recent.then(|| Piece::new(Tone::Dim, format!("{n} {} archived", noun(n))));
        }
        (0, n) => format!("{n} {} paused", noun(n)),
        (n, 0) => format!("{n} {} active", noun(n)),
        (n, paused) => format!("{n} {} active / {paused} paused", noun(n)),
    };
    Some(Piece::new(Tone::Text, text))
}

/// The mark of a session in the same state.
fn mark(state: MissionState) -> Piece {
    Piece::state(match state {
        MissionState::Working => SessionState::Working,
        MissionState::NeedsYou => SessionState::NeedsYou,
        MissionState::WaitingForUsage { until } => SessionState::WaitingForUsage { until },
        MissionState::Done => SessionState::Done,
        MissionState::Resting | MissionState::Paused | MissionState::Archived => {
            return Piece::new(Tone::Dim, "○");
        }
    })
}

/// What a mission does, such as `2 workers`, `no usage until 3pm`, or `paused`. Absent while
/// it waits for its next check.
pub fn doing(state: MissionState, workers: usize, now: Secs, utc_offset: i32) -> Option<String> {
    Some(match state {
        MissionState::NeedsYou => "needs you".into(),
        MissionState::WaitingForUsage { until: Some(at) } => {
            format!("no usage {}", until(at, now, utc_offset))
        }
        MissionState::WaitingForUsage { until: None } => "no usage".into(),
        MissionState::Working => match workers {
            0 => "working".into(),
            1 => "1 worker".into(),
            n => format!("{n} workers"),
        },
        MissionState::Done => "done".into(),
        MissionState::Paused => "paused".into(),
        MissionState::Archived => "archived".into(),
        MissionState::Resting => return None,
    })
}

/// When Vapor looks at it again. A mission that waits for usage goes on when there is some.
fn check(mission: &Mission, cx: &Cx) -> Option<Piece> {
    if let MissionState::WaitingForUsage { until: Some(_) } = mission.state {
        return None;
    }
    let at = when(mission.next_check?, cx.now, cx.utc_offset);
    Some(Piece::new(Tone::Dim, format!("check {at}")))
}

/// What it does now, for the row of its title, and its next check, for the row below. A narrow
/// column has room for one of them.
fn state(mission: &Mission, home: &Home, cx: &Cx) -> (Option<Piece>, Option<Piece>) {
    let roomy = cx.width >= ROOMY;
    let says = match mission.state {
        MissionState::Archived => Some(age(cx.now, mission.updated)),
        // The mark says already that it waits for usage, and the title needs the room.
        MissionState::WaitingForUsage { until: Some(at) } if !roomy => {
            Some(until(at, cx.now, cx.utc_offset))
        }
        state => {
            let workers = open_workers(mission, home).len();
            doing(state, workers, cx.now, cx.utc_offset)
        }
    };
    let tone = match mission.state {
        MissionState::Working | MissionState::NeedsYou => Tone::Text,
        _ => Tone::Dim,
    };
    let (says, check) = (says.map(|says| Piece::new(tone, says)), check(mission, cx));
    if roomy {
        (says, check)
    } else {
        (says.or(check), None)
    }
}

/// Its mark and its title, or as much of the title as fits in the first row.
fn title(mission: &Mission, title: &str) -> Line {
    let words = Piece::new(Tone::Title, title);
    let left = vec![mark(mission.state), Piece::new(Tone::Text, " "), words];
    Line::new(&*mission.id, left)
}

/// The person finds their own words in a log.
fn voice(entry: &LogLine) -> Tone {
    match &*entry.by {
        "You" => Tone::Text,
        _ => Tone::Dim,
    }
}

/// The log for the preview: when, who, and what.
fn log(mission: &Mission, cx: &Cx) -> Vec<Line> {
    let width = usize::from(cx.width.saturating_sub(LOG));
    let mut lines = Vec::new();
    for entry in &mission.log {
        let time = tiles::time(entry.at, cx.now, cx.utc_offset);
        // A narrow preview has no room for times that end in one line. The time is a piece of
        // its own, because the layout moves a row that begins with a space on each side of its
        // first words.
        let time = match cx.width {
            ..60 => format!("{time:<7}"),
            _ => format!("{time:>7}"),
        };
        let by = cut(&entry.by, NAME - 1);
        let by = format!("  {by}{}", " ".repeat(NAME - by.width()));
        let mut head = vec![Piece::new(Tone::Dim, time), Piece::new(Tone::Dim, by)];
        let tone = voice(entry);
        for row in tiles::start(&tiles::plain(&entry.text), width, ENTRY) {
            let indent = if head.is_empty() { LOG } else { 2 };
            let mut left = std::mem::take(&mut head);
            left.push(Piece::new(tone, row));
            lines.push(Line {
                indent,
                ..Line::new("", left)
            });
        }
    }
    lines
}

/// A worker that isn't open, and why.
fn waits(words: &str) -> Piece {
    Piece::new(Tone::Dim, format!("○ {words}"))
}

fn open_workers<'a>(mission: &Mission, home: &'a Home) -> Vec<&'a Session> {
    let sessions = mission.workers.iter().filter_map(|id| home.session(id));
    sessions
        .filter(|s| s.state != SessionState::Closed)
        .collect()
}

/// The manager's line, or the start of the brief until there is one.
fn status(mission: &Mission) -> String {
    let brief = brief(mission);
    let mut lines = mission.status.lines().chain(brief.lines()).map(one_line);
    lines.find(|line| !line.is_empty()).unwrap_or_default()
}

/// The brief. The title of a new mission is its first line, which isn't here again.
fn brief(mission: &Mission) -> String {
    let brief = tiles::plain(&mission.brief);
    let text = brief.trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let bare = |line: &str| one_line(line.trim_start_matches(['#', '-', '*', ' ', '\t']));
    let again = bare(first) == bare(&mission.title);
    let brief = if again { rest } else { text };
    brief.to_owned()
}

fn one_line(text: &str) -> String {
    let text = tiles::plain(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn open_session(id: &str) -> Did {
    Did::And(Then::Ask(HomeRequest::Open {
        session: id.into(),
        from: None,
    }))
}

impl Missions {
    /// Only put archives under a separate heading when there are other missions.
    fn sections<'a>(&self, home: &'a Home) -> (Vec<&'a Mission>, Vec<&'a Mission>) {
        let current = in_order(home, false);
        if !self.open {
            return (current, Vec::new());
        }
        let archived = in_order(home, true);
        if current.is_empty() {
            (archived, Vec::new())
        } else {
            (current, archived)
        }
    }

    /// Every row that can have the highlight, from top to bottom.
    fn rows(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        if !self.open {
            let mut rows = vec![Row::Count];
            if form(home, cx).is_some() {
                let missions = in_order(home, false).into_iter();
                rows.extend(missions.map(|m| Row::Mission(m.id.clone())));
            }
            return rows;
        }
        let (first, archived) = self.sections(home);
        let mission = |m: &&Mission| {
            let workers = open_workers(m, home)
                .into_iter()
                .filter(|_| self.shows_more(m));
            let workers = workers.map(|s| Row::Worker(m.id.clone(), s.id.clone()));
            std::iter::once(Row::Mission(m.id.clone()))
                .chain(workers)
                .collect::<Vec<_>>()
        };
        let mut rows: Vec<_> = first.iter().flat_map(mission).collect();
        if !archived.is_empty() {
            rows.push(Row::Archived);
            if self.archived {
                rows.extend(archived.iter().flat_map(mission));
            }
        }
        if rows.is_empty() {
            rows.push(Row::Count);
        }
        rows
    }

    /// The mission that the highlighted row belongs to.
    fn chosen(&self) -> Option<&str> {
        match &self.at {
            Row::Mission(id) | Row::Worker(id, _) => Some(id),
            Row::Count | Row::Archived => None,
        }
    }

    fn shows_more(&self, mission: &Mission) -> bool {
        self.more && self.chosen() == Some(&mission.id)
    }

    fn go(&mut self, home: &Home, cx: &Cx, index: usize) {
        let rows = self.rows(home, cx);
        self.index = index.min(rows.len() - 1);
        let to = rows[self.index].clone();
        let old = self.chosen().map(str::to_owned);
        self.at = to;
        self.action = 0;
        if old.as_deref() != self.chosen() {
            self.more = false;
            // The rows of the mission above went away, so this one moved up.
            self.find(home, cx);
        }
    }

    /// Looks for the highlighted row again. A worker that went away leaves the highlight to
    /// its mission, and any other row to its neighbour.
    fn find(&mut self, home: &Home, cx: &Cx) {
        let rows = self.rows(home, cx);
        let find = |row: &Row| rows.iter().position(|r| r == row);
        let mission = self.chosen().map(|id| Row::Mission(id.into()));
        if let Some(index) = find(&self.at) {
            self.index = index;
        } else if let Some((row, index)) = mission.and_then(|m| find(&m).map(|i| (m, i))) {
            (self.at, self.index) = (row, index);
        } else {
            self.go(home, cx, self.index);
        }
    }

    /// Opens or closes the list. The highlight stays on its mission as long as that is there.
    fn turn(&mut self, open: bool, home: &Home, cx: &Cx) {
        let at = self.chosen().map(|id| Row::Mission(id.into()));
        *self = Self {
            open,
            at: at.unwrap_or_default(),
            ..Self::default()
        };
        self.find(home, cx);
    }

    /// The missions with `each` rows, as in [`FORMS`]. The open list has two.
    fn items(&self, missions: &[&Mission], each: usize, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut lines = Vec::new();
        for (n, mission) in missions.iter().enumerate() {
            // What can be done with the open one stands apart from the next one.
            if n > 0 && (each == FORMS[0] || self.shows_more(missions[n - 1])) {
                lines.push(Line::blank());
            }
            lines.extend(self.item(mission, each, home, cx));
        }
        lines
    }

    fn item(&self, mission: &Mission, each: usize, home: &Home, cx: &Cx) -> Vec<Line> {
        let more = self.shows_more(mission);
        let id = mission.id.as_str();
        let marked = cx.focused && self.at == Row::Mission(id.into());
        let tap = Some(Tap(format!("mission {id}")));
        let mut title = title(mission, &mission.title);
        let (says, mut check) = state(mission, home, cx);
        title.right.extend(says);
        title.marked = marked;
        title.tap = tap.clone();
        if each == 1 {
            // There is no second row for the check.
            if !title.right.is_empty() && check.is_some() {
                title.right.push(Piece::new(Tone::Dim, "  "));
            }
            title.right.extend(check);
            return vec![title];
        }
        let mut lines = vec![title];
        let mut under = |line: Line| {
            lines.push(Line {
                indent: 2,
                key: id.into(),
                tap: line.tap.clone().or_else(|| tap.clone()),
                ..line
            });
        };
        let taken = check.as_ref().map_or(2, |check| 4 + check.width());
        let width = usize::from(cx.width).saturating_sub(taken).min(LONGEST);
        let status = status(mission);
        let (rows, tone) = if more {
            (wrap(&status, width, 0), Tone::Text)
        } else {
            (vec![cut(&status, width)], Tone::Dim)
        };
        for row in rows {
            let line = Line::new(id, vec![Piece::new(tone, row)]);
            under(line.right(check.take().into_iter().collect()));
        }
        if !more {
            return lines;
        }
        // Its first line stands above as long as the manager has said nothing.
        let known = usize::from(one_line(&mission.status).is_empty());
        let brief = brief(mission);
        let brief = brief.lines().filter(|line| !line.trim().is_empty());
        let brief = brief.skip(known).collect::<Vec<_>>().join("\n");
        let width = usize::from(cx.width).saturating_sub(2).min(LONGEST);
        for row in tiles::start(&brief, width, BRIEF) {
            under(Line::new(id, vec![Piece::new(Tone::Dim, row)]));
        }
        for session in open_workers(mission, home) {
            let mut line = Line::new(
                id,
                vec![Piece::state(session.state), Piece::new(Tone::Text, " ")],
            );
            line.left
                .push(Piece::new(Tone::Text, session.title.as_str()));
            line.marked = cx.focused && self.at == Row::Worker(id.into(), session.id.clone());
            line.tap = Some(Tap(format!("open {}", session.id)));
            if !cx.narrow() {
                let model = [
                    session.family.map(|f| f.name()),
                    session.effort.map(|e| e.name()),
                ];
                let model = model.into_iter().flatten().collect::<Vec<_>>().join(" ");
                line.right.push(Piece::new(Tone::Dim, format!("{model}  ")));
            }
            line.right
                .push(Piece::new(Tone::Dim, age(cx.now, session.updated)));
            under(line);
        }
        for waiting in &mission.waiting {
            under(Line::new(id, vec![waits(waiting)]));
        }
        // The newest entry often is the status, which stands above.
        let newest = mission.log.first().map(|entry| one_line(&entry.text));
        let known = newest.is_some_and(|text| text == status);
        for entry in mission.log.iter().skip(known.into()).take(NEWEST) {
            let mut head = format!("{:<4} ", age(cx.now, entry.at));
            // In a narrow pane, the words need all the room.
            if cx.width >= ROOMY {
                head += &format!("{:<9} ", cut(&entry.by, 9));
            }
            let text = Piece::new(voice(entry), one_line(&entry.text));
            under(Line::new(id, vec![Piece::new(Tone::Dim, head), text]));
        }
        let mut actions = Line::new(id, Vec::new());
        for (n, action) in Action::of(mission.state).iter().enumerate() {
            let on = marked && n == self.action;
            let tone = if on { Tone::On } else { Tone::Text };
            if n > 0 {
                actions.left.push(Piece::new(Tone::Text, "  "));
            }
            let tap = format!("action {n} {id}");
            actions.left.push(Piece::tap(tone, action.word(), tap));
        }
        under(actions);
        lines
    }

    fn carry_out(&self, id: &str, home: &Home, action: usize) -> Did {
        let mission = home.missions.iter().find(|m| m.id == id);
        match mission.and_then(|m| Action::of(m.state).get(action)) {
            Some(Action::Open) => open_session(id),
            Some(Action::Set(act)) => Did::And(Then::Ask(HomeRequest::Mission {
                id: id.into(),
                act: *act,
            })),
            None => Did::Done,
        }
    }
}

impl Part for Missions {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(count) = count(home, cx.now) else {
            return Vec::new();
        };
        let each = if self.open { Some(2) } else { form(home, cx) };
        let mut top = Line::new("missions", vec![count]);
        top.stick = Stick::Top;
        top.marked = cx.focused && (each.is_none() || self.at == Row::Count);
        top.tap = Some(Tap("count".into()));
        let mut lines = vec![top];
        let Some(each) = each else {
            return lines;
        };
        let (first, archived) = self.sections(home);
        if first.is_empty() {
            return lines;
        }
        lines.push(Line::blank());
        lines.extend(self.items(&first, each, home, cx));
        if archived.is_empty() {
            return lines;
        }
        lines.push(Line::blank());
        let mut heading = Line::new("archived", vec![Piece::new(Tone::Text, "Archived")]);
        heading.right = vec![Piece::new(Tone::Dim, archived.len().to_string())];
        heading.marked = cx.focused && self.at == Row::Archived;
        heading.stick = Stick::Heading;
        heading.tap = Some(Tap("archived".into()));
        lines.push(heading);
        if self.archived {
            lines.extend(self.items(&archived, each, home, cx));
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if key.ctrl || key.alt || count(home, cx.now).is_none() {
            return Did::Pass;
        }
        // The pane may have another size since the last key.
        self.find(home, cx);
        let last = self.rows(home, cx).len() - 1;
        // In the open list, a mission takes two rows or more.
        let page = usize::from(cx.rows / 2).max(1);
        match (key.code, self.at.clone()) {
            (Code::Up, _) if self.index == 0 => return Did::Pass,
            (Code::Down, _) if self.index == last => return Did::Pass,
            (Code::Up, _) => self.go(home, cx, self.index - 1),
            (Code::Down, _) => self.go(home, cx, self.index + 1),
            (Code::Enter, Row::Count) => self.turn(true, home, cx),
            // In a wide pane, Right goes on to the sessions beside this.
            (Code::Right, Row::Count) if !cx.tiles => self.turn(true, home, cx),
            (Code::Enter, Row::Mission(id)) => return self.carry_out(&id, home, self.action),
            (Code::Right, Row::Mission(_)) if !self.open => {
                self.turn(true, home, cx);
                self.more = true;
            }
            _ if !self.open => return Did::Pass,
            (Code::PageUp, _) => self.go(home, cx, self.index.saturating_sub(page)),
            (Code::PageDown, _) => self.go(home, cx, self.index + page),
            (Code::Home, _) => self.go(home, cx, 0),
            (Code::End, _) => self.go(home, cx, last),
            (Code::Esc, _) => self.turn(false, home, cx),
            (Code::Enter, Row::Archived) => self.archived = !self.archived,
            (Code::Right, Row::Archived) => self.archived = true,
            (Code::Left, Row::Archived) => self.archived = false,
            (Code::Enter, Row::Worker(_, session)) => return open_session(&session),
            (Code::Right, Row::Mission(_)) if !self.more => self.more = true,
            (Code::Right, Row::Mission(id)) => {
                let mission = home.missions.iter().find(|m| m.id == id);
                let actions = mission.map_or(1, |m| Action::of(m.state).len());
                self.action = (self.action + 1).min(actions - 1);
            }
            (Code::Left, Row::Mission(_)) if self.action > 0 => self.action -= 1,
            (Code::Left, Row::Mission(id) | Row::Worker(id, _)) => {
                self.more = false;
                self.at = Row::Mission(id);
                self.find(home, cx);
            }
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if count(home, cx.now).is_none() {
            return Did::Pass;
        }
        match tap.0.split_once(' ').unwrap_or((&tap.0, "")) {
            ("count", _) => self.turn(!self.open, home, cx),
            ("archived", _) => {
                self.archived = !self.archived;
                self.at = Row::Archived;
                self.find(home, cx);
            }
            ("mission", id) => {
                let again = self.more && self.at == Row::Mission(id.into());
                self.at = Row::Mission(id.into());
                self.find(home, cx);
                // In the open list, the first tap shows what there is to know, and the second
                // opens the chat.
                if again || !self.open {
                    return open_session(id);
                }
                self.more = true;
                self.action = 0;
            }
            ("open", id) => return open_session(id),
            ("action", of) => {
                if let Some((n, id)) = of.split_once(' ') {
                    return self.carry_out(id, home, n.parse().unwrap_or(usize::MAX));
                }
            }
            _ => {}
        }
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        match from {
            From::Above => self.go(home, cx, 0),
            From::Below => self.go(home, cx, usize::MAX),
        }
    }

    fn open(&self) -> bool {
        self.open
    }

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(mission) = home.missions.iter().find(|m| m.id == key) else {
            return Vec::new();
        };
        let width = usize::from(cx.width).saturating_sub(2);
        let under = |tone, rows: Vec<String>| {
            let line = move |row| Line {
                indent: 2,
                ..Line::new("", vec![Piece::new(tone, row)])
            };
            rows.into_iter().map(line)
        };
        let workers = open_workers(mission, home);
        let doing = doing(mission.state, workers.len(), cx.now, cx.utc_offset);
        let facts = [Some(tiles::folder(&mission.folder)), doing];

        let check = check(mission, cx);
        let taken = check.as_ref().map_or(0, |check| check.width() + 2);
        // In the list a long title is cut, so here is the place to read it.
        let mut name = tiles::start(&mission.title, width.saturating_sub(taken), 3).into_iter();
        let mut lines = vec![title(mission, &name.next().unwrap_or_default())];
        lines[0].right.extend(check);
        lines[0].tap = Some(Tap(format!("open {key}")));
        lines.extend(under(Tone::Title, name.collect()));
        lines.extend(tiles::in_rows(facts.into_iter().flatten(), width));
        lines.push(Line::blank());
        let brief = tiles::start(&brief(mission), width, usize::from(cx.rows / 3));
        if !brief.is_empty() {
            lines.extend(under(Tone::Dim, brief));
            lines.push(Line::blank());
        }
        let status = tiles::plain(&mission.status);
        if !status.trim().is_empty() {
            lines.extend(under(Tone::Text, wrap(status.trim(), width, 0)));
            lines.push(Line::blank());
        }
        let most = if workers.len() > 1 {
            WORKER.1
        } else {
            WORKER.0
        };
        let rows = (cx.rows / 2 / workers.len().max(1) as u16).min(most);
        for worker in workers {
            let from = lines.len();
            let cx = Cx { rows, ..*cx };
            let recent = home.recent(&worker.id);
            lines.extend(tiles::preview(worker, recent, &[], home, &cx));
            // What a worker does changes all the time, and nothing below it may move.
            lines.resize(from + usize::from(rows) + 2, Line::blank());
        }
        for waiting in &mission.waiting {
            lines.push(Line::new("", vec![waits(&cut(waiting, width))]));
        }
        if !mission.waiting.is_empty() {
            lines.push(Line::blank());
        }
        lines.extend(log(mission, cx));
        for line in &mut lines {
            line.key = key.into();
        }
        lines
    }

    fn looks_at(&self, key: &str, home: &Home) -> Vec<String> {
        let mission = home.missions.iter().find(|m| m.id == key);
        let workers = mission.map(|mission| open_workers(mission, home));
        let workers = workers.unwrap_or_default().into_iter();
        workers.map(|worker| worker.id.clone()).collect()
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        if count(home, cx.now).is_none() {
            *self = Self::default();
            return;
        }
        self.find(home, cx);
        // A mission that was paused elsewhere has other actions now.
        let state = self
            .chosen()
            .and_then(|id| home.missions.iter().find(|m| m.id == id));
        let actions = state.map_or(1, |m| Action::of(m.state).len());
        self.action = self.action.min(actions - 1);
    }

    fn reply(&mut self, reply: HomeReply, _home: &Home, _cx: &Cx) -> Did {
        match reply {
            HomeReply::Refused { say, .. } => Did::And(Then::Say(say)),
            _ => Did::Done,
        }
    }
}

#[cfg(test)]
#[path = "missions_tests.rs"]
mod tests;
