// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The count of missions, and the list it opens.
//!
//! The list reads like the session list, and it only looks. Enter opens the mission's chat,
//! which is where the person changes it. Right shows its workers, the newest lines of its
//! log, and the few things that can be done from here.

use crate::view::{
    Code, Cx, Did, From, Key, Line, Part, Piece, Stick, Tap, Then, Tone, age, cut, wrap,
};
use vapor_core::usage_outlook::when;
use vapor_proto::home::{
    Home, HomeReply, HomeRequest, LogKind, Mission, MissionAct, MissionState, Place, Secs, Session,
    SessionState,
};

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

/// `5 missions active / 2 paused`, or none when there is nothing to open.
fn count(home: &Home) -> Option<String> {
    let missions = home.missions.iter().map(|m| m.state);
    let missions: Vec<_> = missions.filter(|s| *s != MissionState::Archived).collect();
    let paused = missions
        .iter()
        .filter(|s| **s == MissionState::Paused)
        .count();
    let active = missions.len() - paused;
    let noun = |n| if n == 1 { "mission" } else { "missions" };
    match (active, paused) {
        (0, 0) => None,
        (0, n) => Some(format!("{n} {} paused", noun(n))),
        (n, 0) => Some(format!("{n} {} active", noun(n))),
        (n, paused) => Some(format!("{n} {} active / {paused} paused", noun(n))),
    }
}

fn mark(state: MissionState) -> Piece {
    match state {
        MissionState::Working => Piece::new(Tone::Working, "●"),
        MissionState::NeedsYou => Piece::new(Tone::NeedsYou, "◆"),
        MissionState::WaitingForUsage { .. } => Piece::new(Tone::Low, "◆"),
        MissionState::Done => Piece::new(Tone::Done, "○"),
        MissionState::Resting | MissionState::Paused | MissionState::Archived => {
            Piece::new(Tone::Dim, "○")
        }
    }
}

/// What a mission does, such as `2 workers`, `no usage until 3pm`, or `paused`. Absent while
/// it waits for its next check.
pub fn doing(state: MissionState, workers: usize, now: Secs, utc_offset: i32) -> Option<String> {
    Some(match state {
        MissionState::NeedsYou => "needs you".into(),
        MissionState::WaitingForUsage { until: Some(at) } => {
            format!("no usage until {}", when(at, now, utc_offset))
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

/// What it does now, and when Vapor looks at it again.
fn state(mission: &Mission, home: &Home, cx: &Cx) -> Vec<Piece> {
    if mission.state == MissionState::Archived {
        return vec![Piece::new(Tone::Dim, age(cx.now, mission.updated))];
    }
    let workers = open_workers(mission, home).len();
    let doing = match mission.state {
        // The mark says already that it waits for usage, and the title needs the room.
        MissionState::WaitingForUsage { until: Some(at) } if cx.narrow() => {
            Some(format!("until {}", when(at, cx.now, cx.utc_offset)))
        }
        state => doing(state, workers, cx.now, cx.utc_offset),
    };
    let check = mission
        .next_check
        .map(|at| format!("check {}", when(at, cx.now, cx.utc_offset)));
    match (doing, check) {
        (Some(doing), Some(check)) if !cx.narrow() => vec![
            Piece::new(Tone::Text, doing),
            Piece::new(Tone::Dim, format!("  {check}")),
        ],
        (Some(doing), _) => vec![Piece::new(Tone::Text, doing)],
        (None, check) => vec![Piece::new(Tone::Dim, check.unwrap_or_default())],
    }
}

fn open_workers<'a>(mission: &Mission, home: &'a Home) -> Vec<&'a Session> {
    let sessions = mission.workers.iter().filter_map(|id| home.session(id));
    sessions
        .filter(|s| s.state != SessionState::Closed)
        .collect()
}

/// The manager's line, or the start of the brief until there is one.
fn status(mission: &Mission) -> &str {
    let mut lines = mission.status.lines().chain(mission.brief.lines());
    lines
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn open_session(id: &str) -> Did {
    Did::And(Then::Ask(HomeRequest::Open {
        session: id.into(),
        from: None,
    }))
}

impl Missions {
    /// Every row that can have the highlight, from top to bottom.
    fn rows(&self, home: &Home) -> Vec<Row> {
        if !self.open {
            return vec![Row::Count];
        }
        let archived = in_order(home, true);
        let shown = archived.iter().filter(|_| self.archived);
        let heading = (!archived.is_empty()).then_some(Row::Archived);
        let mission = |m: &&Mission| {
            let workers = open_workers(m, home)
                .into_iter()
                .filter(|_| self.shows_more(m));
            let workers = workers.map(|s| Row::Worker(m.id.clone(), s.id.clone()));
            std::iter::once(Row::Mission(m.id.clone()))
                .chain(workers)
                .collect::<Vec<_>>()
        };
        let mut rows: Vec<_> = in_order(home, false).iter().flat_map(mission).collect();
        rows.extend(heading);
        rows.extend(shown.flat_map(mission));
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

    fn go(&mut self, home: &Home, index: usize) {
        let rows = self.rows(home);
        self.index = index.min(rows.len() - 1);
        let to = rows[self.index].clone();
        let old = self.chosen().map(str::to_owned);
        self.at = to;
        self.action = 0;
        if old.as_deref() != self.chosen() {
            self.more = false;
            // The rows of the mission above went away, so this one moved up.
            self.find(home);
        }
    }

    /// Looks for the highlighted row again. A worker that went away leaves the highlight to
    /// its mission, and any other row to its neighbour.
    fn find(&mut self, home: &Home) {
        let rows = self.rows(home);
        let find = |row: &Row| rows.iter().position(|r| r == row);
        let mission = self.chosen().map(|id| Row::Mission(id.into()));
        if let Some(index) = find(&self.at) {
            self.index = index;
        } else if let Some((row, index)) = mission.and_then(|m| find(&m).map(|i| (m, i))) {
            (self.at, self.index) = (row, index);
        } else {
            self.go(home, self.index);
        }
    }

    fn show(&mut self, home: &Home) {
        *self = Self {
            open: true,
            ..Self::default()
        };
        self.go(home, 0);
    }

    fn close(&mut self) {
        *self = Self::default();
    }

    fn items(&self, missions: &[&Mission], home: &Home, cx: &Cx) -> Vec<Line> {
        let mut lines = Vec::new();
        for (n, mission) in missions.iter().enumerate() {
            // What can be done with the open one stands apart from the next one.
            if n > 0 && self.shows_more(missions[n - 1]) {
                lines.push(Line::blank());
            }
            lines.extend(self.item(mission, home, cx));
        }
        lines
    }

    fn item(&self, mission: &Mission, home: &Home, cx: &Cx) -> Vec<Line> {
        let more = self.shows_more(mission);
        let id = mission.id.as_str();
        let marked = cx.focused && self.at == Row::Mission(id.into());
        let tap = Some(Tap(format!("mission {id}")));
        let mut title = Line::new(id, vec![mark(mission.state), Piece::new(Tone::Text, " ")]);
        title
            .left
            .push(Piece::new(Tone::Title, mission.title.as_str()));
        title.right = state(mission, home, cx);
        title.marked = marked;
        title.tap = tap.clone();
        let mut lines = vec![title];
        let mut under = |line: Line| {
            lines.push(Line {
                indent: 2,
                key: id.into(),
                tap: line.tap.clone().or_else(|| tap.clone()),
                ..line
            });
        };
        let width = usize::from(cx.width.saturating_sub(2));
        let status = status(mission);
        if !more {
            if !status.is_empty() {
                under(Line::new(
                    id,
                    vec![Piece::new(Tone::Dim, cut(status, width))],
                ));
            }
            return lines;
        }
        for row in wrap(status, width, 0) {
            under(Line::new(id, vec![Piece::new(Tone::Text, row)]));
        }
        for session in open_workers(mission, home) {
            let mut line = Line::new(id, vec![worker_mark(session), Piece::new(Tone::Text, " ")]);
            line.left
                .push(Piece::new(Tone::Text, session.title.as_str()));
            line.marked = cx.focused && self.at == Row::Worker(id.into(), session.id.clone());
            line.tap = Some(Tap(format!("session {}", session.id)));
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
        // The newest entry often is the status, which stands above.
        let newest = mission.log.first().map(|entry| one_line(&entry.text));
        let known = newest.is_some_and(|text| text == one_line(status));
        for entry in mission.log.iter().skip(known.into()) {
            let (ago, by) = (age(cx.now, entry.at), cut(&entry.by, 9));
            let text = one_line(&entry.text);
            let tone = match entry.kind {
                LogKind::Problem => Tone::Low,
                _ => Tone::Text,
            };
            let head = Piece::new(Tone::Dim, format!("{ago:<4} {by:<9} "));
            under(Line::new(id, vec![head, Piece::new(tone, text)]));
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

fn worker_mark(session: &Session) -> Piece {
    match session.state {
        SessionState::Working => Piece::new(Tone::Working, "●"),
        SessionState::NeedsYou => Piece::new(Tone::NeedsYou, "◆"),
        SessionState::WaitingForUsage { .. } => Piece::new(Tone::Low, "◆"),
        SessionState::Done | SessionState::Closed => Piece::new(Tone::Done, "○"),
    }
}

impl Part for Missions {
    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(count) = count(home) else {
            return Vec::new();
        };
        let mut top = Line::new("missions", vec![Piece::new(Tone::Text, count)]);
        top.stick = Stick::Top;
        top.marked = cx.focused && self.at == Row::Count;
        top.tap = Some(Tap("count".into()));
        let mut lines = vec![top];
        if !self.open {
            return lines;
        }
        lines.push(Line::blank());
        lines.extend(self.items(&in_order(home, false), home, cx));
        let archived = in_order(home, true);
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
            lines.extend(self.items(&archived, home, cx));
        }
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if key.ctrl || key.alt || count(home).is_none() {
            return Did::Pass;
        }
        if !self.open {
            if !matches!(key.code, Code::Enter | Code::Right) {
                return Did::Pass;
            }
            self.show(home);
            return Did::Done;
        }
        let last = self.rows(home).len() - 1;
        // A mission takes two rows or more.
        let page = usize::from(cx.rows / 2).max(1);
        match (key.code, self.at.clone()) {
            (Code::Up, _) if self.index == 0 => return Did::Pass,
            (Code::Down, _) if self.index == last => return Did::Pass,
            (Code::Up, _) => self.go(home, self.index - 1),
            (Code::Down, _) => self.go(home, self.index + 1),
            (Code::PageUp, _) => self.go(home, self.index.saturating_sub(page)),
            (Code::PageDown, _) => self.go(home, self.index + page),
            (Code::Home, _) => self.go(home, 0),
            (Code::End, _) => self.go(home, last),
            (Code::Esc, _) => self.close(),
            (Code::Enter, Row::Archived) => self.archived = !self.archived,
            (Code::Right, Row::Archived) => self.archived = true,
            (Code::Left, Row::Archived) => self.archived = false,
            (Code::Enter, Row::Worker(_, session)) => return open_session(&session),
            (Code::Enter, Row::Mission(id)) => return self.carry_out(&id, home, self.action),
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
                self.find(home);
            }
            (Code::Enter | Code::Right | Code::Left, Row::Count) => {}
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, _cx: &Cx) -> Did {
        match tap.0.split_once(' ').unwrap_or((&tap.0, "")) {
            ("count", _) if self.open => self.close(),
            ("count", _) => self.show(home),
            ("archived", _) => {
                self.archived = !self.archived;
                self.at = Row::Archived;
                self.find(home);
            }
            // The first tap shows what there is to know, and the second opens the chat.
            ("mission", id) if self.more && self.at == Row::Mission(id.into()) => {
                return open_session(id);
            }
            ("mission", id) => {
                self.at = Row::Mission(id.into());
                self.more = true;
                self.action = 0;
                self.find(home);
            }
            ("session", id) => return open_session(id),
            ("action", of) => {
                if let Some((n, id)) = of.split_once(' ') {
                    return self.carry_out(id, home, n.parse().unwrap_or(usize::MAX));
                }
            }
            _ => {}
        }
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, _cx: &Cx) {
        match from {
            From::Above => self.go(home, 0),
            From::Below => self.go(home, usize::MAX),
        }
    }

    fn open(&self) -> bool {
        self.open
    }

    fn changed(&mut self, home: &Home, _cx: &Cx) {
        if count(home).is_none() {
            return self.close();
        }
        self.find(home);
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
