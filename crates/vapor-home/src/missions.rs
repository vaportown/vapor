// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Each mission tile shows its title, project, and state above the manager's
//! latest update and seven days of fuel. A bar compares active missions.
//!
//! Tap a mission or press Enter to read its brief and log. Opening the
//! detail puts actions and worker links above the updates.

use crate::controls::{ChoiceRows, pill_rows};
use crate::fit::{self, Token};
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, From, Group, HEAD, Head, Join, Key, Line, Part, Piece, Tap,
    Then, Tiles, Tone, Which, age, cut, flow,
};
use crate::{markdown, queue, tiles};
use vapor_core::usage_outlook::{clock, short, until, when};
use vapor_proto::home::{
    Home, HomeReply, HomeRequest, LogLine, Mission, MissionAct, MissionState, Need, ReportPause,
    Secs, Session, SessionState,
};

use vapor_proto::missions::{EntryKind, MissionActivity, MissionReport, MissionSummary};

/// From this width on, the log in the list says who wrote each line.
const ROOMY: u16 = 52;
/// A longer line is hard to read.
const LONGEST: usize = 80;
/// Rows of the brief and entries of the log in the list. The preview has more of both.
const BRIEF: usize = 3;
const NEWEST: usize = 6;

/// Cells of the bar, and in a narrow row.
const BAR: [u16; 2] = [12, 6];
/// Cells that a title leaves for a gap and the shortest words for what the mission does, such as
/// `Thu 12:47a`.
const DOES: usize = 12;
/// Cells for what a mission does, enough for `needs you`. The column never gets narrower, so
/// nothing beside it moves when a mission begins to wait.
const STATE: usize = 9;
/// From this percentage of its limit on, the row says how much of it a mission used.
const CLOSE: u64 = 80;
const WEEK: Secs = 7 * 86_400;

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
    /// Every mission has a row, however many there are, and the archived ones have a heading.
    open: bool,
    /// The row with the highlight, and where it was, in case the row goes away.
    at: Row,
    index: usize,
    /// Shows more of the mission that has the highlight.
    more: bool,
    /// Tapping back to the Missions tab restores the brief for the same row.
    resume_brief: bool,
    /// Which of its actions is highlighted.
    action: Action,
    /// Shows the archived missions.
    archived: bool,
}

/// A row that can have the highlight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Row {
    /// The heading, which the loop draws.
    #[default]
    Head,
    Mission(String),
    /// A worker's session, under its mission.
    Worker(String, String),
    /// Stands for the missions that the pane has no room for.
    Rest,
    /// Shows and hides the archived missions.
    Archived,
}

/// What the person can do with a mission from here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Action {
    #[default]
    Open,
    View,
    Set(MissionAct),
}

impl Action {
    const fn word(self) -> &'static str {
        match self {
            Self::Open => " Open chat ",
            Self::View => " View ",
            Self::Set(MissionAct::Pause) => " Pause ",
            // Opening an archived mission brings it back paused, and this one lets it go on.
            Self::Set(MissionAct::Resume | MissionAct::Reopen) => " Resume ",
            Self::Set(MissionAct::ResumeAfterReport { .. }) => " Resume past report ",
            Self::Set(MissionAct::CheckNow) => " Check now ",
            Self::Set(MissionAct::Archive) => " Archive ",
        }
    }

    // A delayed tap must not fall through to the action that moved into its place.
    fn key(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Open => "open",
            Self::View => "view",
            Self::Set(MissionAct::Pause) => "pause",
            Self::Set(MissionAct::Resume) => "resume",
            Self::Set(MissionAct::ResumeAfterReport { revision }) => {
                return format!("report-{revision}").into();
            }
            Self::Set(MissionAct::Reopen) => "reopen",
            Self::Set(MissionAct::CheckNow) => "check",
            Self::Set(MissionAct::Archive) => "archive",
        }
        .into()
    }

    const fn of(mission: &Mission) -> &'static [Self] {
        match mission.state {
            MissionState::Archived => &[Self::Open, Self::Set(MissionAct::Reopen)],
            _ if !active(mission) => &[
                Self::Open,
                Self::Set(MissionAct::Resume),
                Self::Set(MissionAct::Archive),
            ],
            _ => &[
                Self::Open,
                Self::Set(MissionAct::Pause),
                Self::Set(MissionAct::CheckNow),
                Self::Set(MissionAct::Archive),
            ],
        }
    }

    fn available(mission: &Mission, home: &Home, now: Secs) -> impl Iterator<Item = Self> {
        let view = home.views.iter().any(
            |c| matches!(&c.subject,vapor_proto::views::Subject::Mission(id) if id==&mission.id),
        );
        let restricted = crate::picker::restricted(home);
        let report = report_pause(mission, now);
        Self::of(mission)
            .iter()
            .copied()
            .filter(move |action| {
                !restricted
                    || !matches!(
                        action,
                        Self::Set(MissionAct::Resume | MissionAct::Reopen | MissionAct::CheckNow)
                    )
            })
            .filter_map(move |action| match (action, report) {
                (Self::Set(MissionAct::Resume), Some(ReportPause::Limited)) => None,
                (Self::Set(MissionAct::Resume), Some(ReportPause::Resume { revision })) => {
                    Some(Self::Set(MissionAct::ResumeAfterReport { revision }))
                }
                _ => Some(action),
            })
            .chain(view.then_some(Self::View))
    }

    /// Where the highlight is once the mission has this state. Pausing and resuming are one
    /// switch. It never moves from one action to another one that stands in the same place.
    fn after(self, mission: &Mission, home: &Home, now: Secs) -> Self {
        let turned = match self {
            Self::Set(MissionAct::Pause) => Self::Set(MissionAct::Resume),
            Self::Set(MissionAct::Resume) => Self::Set(MissionAct::Pause),
            other => other,
        };
        let there = |action: &Self| Self::available(mission, home, now).any(|a| a == *action);
        [self, turned].into_iter().find(there).unwrap_or_default()
    }
}

/// What needs the person, then what works, then what Vapor looks at next, and at last what is
/// paused. Of the archived ones, the newest comes first.
fn in_order(home: &Home, archived: bool) -> Vec<&Mission> {
    let place = |m: &Mission| match m.state {
        MissionState::NeedsYou => (0, 0),
        MissionState::Working => (1, 0),
        MissionState::WaitingForUsage { until: Some(at) } => (2, at),
        MissionState::WaitingForUsage { until: None }
        | MissionState::Done
        | MissionState::Resting => (2, m.next_check.unwrap_or(Secs::MAX)),
        MissionState::Paused => (3, 0),
        MissionState::Archived => (4, Secs::MAX - m.updated),
    };
    let missions = home.missions.iter();
    let mut missions: Vec<_> = missions
        .filter(|m| (m.state == MissionState::Archived) == archived)
        .collect();
    missions.sort_by_cached_key(|m| (place(m), m.title.to_lowercase(), m.id.clone()));
    missions
}

const fn active(mission: &Mission) -> bool {
    match mission.state {
        MissionState::Paused | MissionState::Archived => false,
        MissionState::Done => mission.next_check.is_some(),
        MissionState::NeedsYou if mission.auto_stop.is_some() => mission.next_check.is_some(),
        _ => true,
    }
}

pub(crate) fn any_active(home: &Home) -> bool {
    home.missions.iter().any(active)
}

/// For a week after the last archive, the heading stays, so that the mission is within reach.
fn any(home: &Home, now: Secs) -> bool {
    let shows =
        |m: &Mission| m.state != MissionState::Archived || now.saturating_sub(m.updated) < WEEK;
    home.missions.iter().any(shows)
}

// [missions.stop] A pause can leave a question open. Its answer does not resume work.
fn request<'a>(mission: &Mission, home: &'a Home) -> Option<&'a Need> {
    if !matches!(mission.state, MissionState::NeedsYou | MissionState::Paused) {
        return None;
    }
    home.needs
        .iter()
        .find(|need| need.mission.as_ref() == Some(&mission.id) && queue::stops(need))
}

/// The sign of a session in the same state, as `tiles::sign` has it.
fn sign(mission: &Mission, home: &Home) -> Piece {
    if let Some(need) = request(mission, home) {
        return queue::sign(need);
    }
    let (tone, sign) = match mission.state {
        MissionState::NeedsYou => (Tone::Caution, "!"),
        MissionState::Working => (Tone::Working, "●"),
        MissionState::WaitingForUsage { .. } => (Tone::Dim, "%"),
        MissionState::Done => (Tone::Done, "○"),
        MissionState::Paused if mission.failed => (Tone::NeedsYou, "✗"),
        MissionState::Resting | MissionState::Paused | MissionState::Archived => (Tone::Dim, "○"),
    };
    Piece::new(tone, sign)
}

/// [missions.stop] An open request can belong to an active or a paused mission.
pub const fn request_status(active: bool) -> &'static str {
    if active {
        "active, needs you"
    } else {
        "paused, needs you"
    }
}

/// What a mission does, such as `2 workers`, `waits until 3pm`, or `paused`. Absent while it
/// waits for its next check.
pub fn doing(state: MissionState, workers: usize, now: Secs, utc_offset: i32) -> Option<String> {
    Some(match state {
        MissionState::NeedsYou => "needs you".into(),
        MissionState::WaitingForUsage { until: Some(at) } => {
            format!("waits {}", until(at, now, utc_offset))
        }
        MissionState::WaitingForUsage { until: None } => "waits for usage".into(),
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
fn check(mission: &Mission, cx: &Cx) -> Option<String> {
    if let MissionState::WaitingForUsage { until: Some(_) } = mission.state {
        return None;
    }
    let at = mission.next_check?;
    // The row has the minute, so this has it, too. `when` rounds to hours from a day on.
    let words = match at.saturating_sub(cx.now) {
        86_400.. => clock(at, cx.now, cx.utc_offset),
        _ => when(at, cx.now, cx.utc_offset),
    };
    Some(format!("check {words}"))
}

/// What it used in the last seven days. Vapor may not know.
fn week(mission: &Mission) -> Option<u32> {
    let fuel = mission.fuel?;
    (fuel.week > 0 || !fuel.week_at_least()).then_some(fuel.week)
}

/// How much of its limit it used, in percent, once that is worth a word.
fn close(mission: &Mission) -> Option<u64> {
    let limit = mission.limit.filter(|limit| *limit > 0)?;
    let used = u64::from(week(mission)?) * 100 / u64::from(limit);
    (used >= CLOSE).then_some(used.min(999))
}

/// `118`, `1.2k`, `12k`, `118k`, or `1.2M`, so a column of them takes four cells.
fn few(n: u32) -> String {
    let (tenths, unit) = match n {
        0..1_000 => return n.to_string(),
        1_000..1_000_000 => (n / 100, 'k'),
        _ => (n / 100_000, 'M'),
    };
    match tenths {
        0..100 => format!("{}.{}{unit}", tenths / 10, tenths % 10),
        _ => format!("{}{unit}", tenths / 10),
    }
}

/// The whole number: `12,690`.
fn exact(n: u32) -> String {
    let digits = n.to_string();
    let mut words = String::new();
    for (nth, digit) in digits.chars().enumerate() {
        if nth > 0 && (digits.len() - nth).is_multiple_of(3) {
            words.push(',');
        }
        words.push(digit);
    }
    words
}

/// `118 fuel in 7 days`, and `940 in all`.
fn used(mission: &Mission) -> Option<(String, String)> {
    let (week, fuel) = (week(mission)?, mission.fuel?);
    let least = |more| if more { "at least " } else { "" };
    let week = format!(
        "{}{} fuel in 7 days",
        least(fuel.week_at_least()),
        exact(week)
    );
    let all = format!("{}{} in all", least(fuel.all_at_least()), exact(fuel.all));
    Some((week, all))
}

/// `every hour`, or `every 3 days`.
fn every(often: Secs) -> String {
    let units = [(86_400, "day"), (3_600, "hour"), (60, "minute")];
    let fits = |(secs, _): &(Secs, _)| often.is_multiple_of(*secs) || often >= 2 * secs;
    let (secs, unit) = units.into_iter().find(fits).unwrap_or(units[2]);
    match (often + secs / 2) / secs {
        0 | 1 => format!("every {unit}"),
        n => format!("every {n} {unit}s"),
    }
}

/// How often it starts a worker, and when Vapor looks at it again.
fn often(mission: &Mission, cx: &Cx) -> [Option<String>; 2] {
    let next = check(mission, cx).map(|check| format!("next {check}"));
    [mission.every.map(every), next]
}

/// The models that it may use.
fn models(mission: &Mission) -> String {
    let names: Vec<_> = mission.models.iter().map(|family| family.name()).collect();
    if names.is_empty() {
        return "any model".into();
    }
    names.join(", ")
}

// A deadline can pass while the person reads this screen.
fn report_pause(mission: &Mission, now: Secs) -> Option<ReportPause> {
    let pause = mission.report_pause?;
    Some(if mission.auto_stop.is_some_and(|p| p.expired(now)) {
        ReportPause::Limited
    } else {
        pause
    })
}

pub fn activity_label(activity: MissionActivity) -> &'static str {
    match activity {
        MissionActivity::Landing => "landing",
        MissionActivity::ManagerReview => "manager follow-up",
        MissionActivity::Scheduled => "scheduled",
    }
}

/// What it does, or when Vapor looks at it again, and shorter words for a narrow row.
fn state(mission: &Mission, home: &Home, cx: &Cx) -> Token {
    let time = |at| match at <= cx.now {
        true => "now".into(),
        false => short(at, cx.now, cx.utc_offset),
    };
    let dim = |words: String| Token::new(Tone::Dim, words);
    let asking = || Token::new(Tone::Caution, request_status(active(mission))).or(8, "needs you");
    match (mission.state, close(mission)) {
        (MissionState::NeedsYou, _) => asking(),
        (MissionState::WaitingForUsage { until: Some(at) }, _) if at > cx.now => {
            let at = time(at);
            let words = dim(format!("waits until {at}"));
            words.or(5, format!("until {at}")).or(8, at)
        }
        (MissionState::WaitingForUsage { .. }, _) => dim("waits for usage".into()).or(5, "waits"),
        (MissionState::Paused, _) if request(mission, home).is_some() => {
            if mission.failed {
                Token::new(Tone::NeedsYou, "failed, needs you").or(8, "needs you")
            } else if mission.report_pause.is_some() {
                Token::new(Tone::Caution, "report pause, needs you")
                    .or(5, "report, needs you")
                    .or(8, "needs you")
            } else {
                asking()
            }
        }
        (MissionState::Paused, _) if mission.failed => Token::new(Tone::NeedsYou, "failed"),
        (MissionState::Paused, _) if mission.report_pause.is_some() => {
            if report_pause(mission, cx.now) == Some(ReportPause::Limited) {
                dim("paused at report, stop limit reached".into()).or(5, "stop limit")
            } else {
                dim("paused at report time".into()).or(5, "report pause")
            }
        }
        (MissionState::Paused, _) => dim("paused".into()),
        (MissionState::Archived, _) => dim(age(cx.now, mission.updated)),
        (_, Some(used)) => {
            let words = Token::new(Tone::Caution, format!("{used}% of its limit"));
            words.or(5, format!("{used}% limit"))
        }
        (MissionState::Working, _) => Token::new(Tone::Working, "working"),
        (MissionState::Done, _) if !active(mission) => {
            dim("brief complete".into()).or(5, "complete")
        }
        (MissionState::Done, _) => dim("done, still checking".into()).or(5, "checking"),
        (MissionState::Resting, _) => {
            let Some(at) = mission.next_check.map(time) else {
                return Token::none();
            };
            match mission.summary.activity {
                Some(activity) => {
                    let label = activity_label(activity);
                    let short = match activity {
                        MissionActivity::Scheduled => at.as_str(),
                        MissionActivity::ManagerReview => "follow-up",
                        MissionActivity::Landing => label,
                    };
                    dim(format!("{label} {at}")).or(5, short)
                }
                None => dim(at),
            }
        }
    }
}

/// What the rows of a list have in common.
#[derive(Debug, Clone, Copy, Default)]
struct Scale {
    /// The most that an active mission used, which fills its bar. One number alone has nothing
    /// to compare with.
    most: Option<u32>,
    /// The digits of the longest number.
    digits: usize,
}

impl Scale {
    fn bars(home: &Home) -> Self {
        // Only compare active missions. A single reading has nothing to compare with.
        let mut compared = home.missions.iter().filter(|m| active(m)).filter_map(week);
        let most = compared.next().zip(compared.max()).map(|(a, b)| a.max(b));
        Self { most, digits: 0 }
    }

    /// How much of the most this one used, in percent. A paused one is compared with nothing.
    fn part(self, mission: &Mission) -> Option<u8> {
        let (most, week) = self.most.zip(week(mission)).filter(|_| active(mission))?;
        let part = u64::from(week) * 100 / u64::from(most.max(1));
        Some(if week > 0 { part.max(1) as u8 } else { 0 })
    }
}

const fn bar(left: u8, cells: u16) -> Piece {
    let tone = Tone::Text;
    Piece::Bar { left, cells, tone }
}

/// The tone of what a mission used. It warns before the limit.
fn warns(mission: &Mission) -> Tone {
    close(mission).map_or(Tone::Dim, |_| Tone::Caution)
}

/// One row for each of these, with everything in columns.
fn table(missions: &[&Mission], scale: Scale, home: &Home, cx: &Cx) -> Vec<Line> {
    let longest = missions.iter().map(|m| one_line(&m.title).width()).max();
    let width = usize::from(cx.width);
    // The cells that a title needs before the rest may have any. In a narrow row the code and
    // the bar stay beside a third of them, and in a wider one the title is whole before the bar
    // gets long. They grow no faster than the pane, so nothing gets shorter in a wider one.
    let least = (width / 3).max(width.saturating_sub(32)).min(32);
    let least = least.min(longest.unwrap_or(0));
    let row = |mission: &&Mission| {
        // These days say little about an archived mission. The foot has what it used in all.
        let week = week(mission).filter(|_| mission.state != MissionState::Archived);
        let bars = scale.part(mission).map(|left| {
            let long = Token::of(bar(left, BAR[0]));
            long.or_piece(20, bar(left, BAR[1])).or(35, "")
        });
        let fuel = week.map(|week| {
            let short = format!("{}f", few(week));
            // Without a bar before it, it stands two cells from the title.
            let alone = short.width() + usize::from(scale.most.is_some());
            let words = Token::new(warns(mission), format!("{} fuel", few(week)));
            let words = words.or(10, &*short).or(35, short).cells(alone);
            words.or(40, "").ends()
        });
        let left = vec![
            Token::of(sign(mission, home)),
            Token::title(Tone::Title, one_line(&mission.title), least),
            Token::new(Tone::Dim, &*mission.code).or(30, "").gap("  "),
            bars.unwrap_or_else(Token::none).gap("  "),
            fuel.unwrap_or_else(Token::none)
                .gap(scale.most.map_or("  ", |_| " ")),
        ];
        (left, vec![state(mission, home, cx).cells(STATE).ends()])
    };
    fit::table(missions.iter().map(row).collect(), cx.width)
}

/// The first of two rows: the title, and what the mission does. That has shorter words before
/// the title is cut. Nothing stands in columns here, so the title gets all the other cells.
fn titled(mission: &Mission, home: &Home, cx: &Cx) -> Line {
    let title = one_line(&mission.title);
    // The sign and the cell after it have theirs already.
    let least = usize::from(cx.width).saturating_sub(2 + DOES);
    let mut least = title.width().min(least);
    let mut right = Vec::new();
    let mut state = state(mission, home, cx);
    if cx.tiles {
        let project = match crate::names::last(&mission.folder) {
            "" | "~" | "/" => mission.code.as_str(),
            project => project,
        };
        if !project.is_empty() {
            let (tone, badge) = tiles::project(project, 12);
            least = least.min(16);
            right.push(Token::new(tone, badge).or(10, ""));
            state = state.gap("  ");
        }
    } else if cx.narrow() {
        state = state.tap(format!("details {}", mission.id));
    }
    right.push(state);
    let title = Token::title(Tone::Title, title, least).gap(" ");
    let left = vec![Token::of(sign(mission, home)), title];
    fit::line(left, right, cx.width)
}

/// The right edge aligns the fuel across tiles. Keep room for the update
/// before adding the next check or the comparison bar.
fn update(mission: &Mission, home: &Home, cx: &Cx) -> Line {
    let width = cx.width.saturating_sub(2);
    let mut words = list_status(mission, cx);
    if words.is_empty() {
        words = mission.every.map(every).unwrap_or_else(|| models(mission));
    }
    let mut right = Vec::new();
    if mission.state != MissionState::Resting
        && let Some(next) = check(mission, cx)
    {
        right.push(Token::new(Tone::Dim, next).or(1, ""));
    }
    if let Some(used) = week(mission).filter(|_| mission.state != MissionState::Archived) {
        if cx.width >= 36
            && let Some(part) = Scale::bars(home).part(mission)
        {
            right.push(Token::of(bar(part, BAR[1])).gap("  "));
        }
        right.push(Token::new(warns(mission), format!("{}f", few(used))).gap(" "));
    }
    let least = words
        .width()
        .min(16)
        .min(usize::from(width.saturating_sub(9)));
    Line {
        indent: 2,
        ..fit::line(vec![Token::title(Tone::Dim, words, least)], right, width)
    }
}

/// The second row: where it works, what it used, and these words, as many as fit.
fn below(mission: &Mission, scale: Scale, words: &str, cx: &Cx, more: bool) -> Line {
    // In a narrow pane the words need the cells of the bar. Only the width decides, so nothing
    // moves when the manager says something else.
    let (cells, unit) = match cx.width {
        _ if cx.narrow() => (0, "f"),
        ..70 => (8, "f"),
        _ => (BAR[0], " fuel"),
    };
    let week = week(mission);
    let bars = scale.most.filter(|_| cells > 0 && week.is_some()).map(|_| {
        // The number of a paused one stays below the others.
        let none = || Piece::new(Tone::Dim, " ".repeat(cells.into()));
        let bar = scale.part(mission).map(|left| bar(left, cells));
        Token::of(bar.unwrap_or_else(none))
    });
    let fuel = week.map(|week| {
        let number = format!("{:>1$}{unit}", few(week), scale.digits);
        Token::new(warns(mission), number)
    });
    let row = vec![
        Token::new(Tone::Dim, &*mission.code),
        bars.unwrap_or_else(Token::none).gap(" "),
        fuel.unwrap_or_else(Token::none).gap(" "),
        Token::title(Tone::Dim, words, 8),
    ];
    let width = cx.width.saturating_sub(2).min(LONGEST as u16);
    // [missions.list] Show the way back on the row the person tapped.
    let mut right = Vec::new();
    if cx.narrow() {
        let (label, short) = if more {
            ("Less ▴", "▴")
        } else {
            ("More ▾", "▾")
        };
        right.push(
            Token::new(Tone::Title, label)
                .or(1, short)
                .tap(format!("details {}", mission.id)),
        );
    }
    Line {
        indent: 2,
        ..fit::line(row, right, width)
    }
}

/// Auto-stop policy in words, such as `stops when the brief is met, max 5 checks`.
fn auto_stop(mission: &Mission, cx: &Cx) -> Option<String> {
    let policy = mission.auto_stop?;
    if mission.state == MissionState::Done && mission.next_check.is_none() {
        return Some("Brief complete. Checks stopped.".into());
    }
    let mut parts = vec!["stops when the brief is met".to_owned()];
    if let Some(max) = policy.max_checks {
        let word = if max == 1 { "check" } else { "checks" };
        parts.push(format!("max {max} {word}"));
    }
    if let Some(at) = policy.until {
        parts.push(format!("until {}", clock(at, cx.now, cx.utc_offset)));
    }
    Some(parts.join(", "))
}

/// Where it works, how often, and on which models. Then what it used, and what fuel is.
fn facts(mission: &Mission, width: usize, cx: &Cx) -> Vec<Line> {
    let folder = tiles::folder(&mission.folder);
    let often = often(mission, cx).into_iter().flatten();
    let facts = [folder]
        .into_iter()
        .chain(often)
        .chain(auto_stop(mission, cx));
    let mut lines = tiles::in_rows(facts.chain([models(mission)]), width);
    if let Some(checks) = &mission.checks {
        let tone = if checks.problem.is_some() {
            Tone::Caution
        } else {
            Tone::Dim
        };
        lines.extend(words_in(tone, flow(&checks.summary(), width, 0)));
    }
    let Some((week, all)) = used(mission) else {
        return lines;
    };
    lines.extend(tiles::in_rows([week, all], width));
    if let Some((used, limit)) = close(mission).zip(mission.limit) {
        let words = format!("{used}% of its limit of {} in 7 days", exact(limit));
        lines.extend(words_in(Tone::Caution, flow(&words, width, 0)));
    }
    let price = "One fuel is one US cent at API prices.";
    lines.extend(words_in(Tone::Dim, flow(price, width, 0)));
    lines
}

/// A row that belongs to the title above it.
fn under(left: Vec<Piece>) -> Line {
    Line {
        indent: 2,
        ..Line::new("", left)
    }
}

fn words_in(tone: Tone, rows: Vec<(String, Join)>) -> impl Iterator<Item = Line> {
    let words = move |(row, join)| under(vec![Piece::new(tone, row)]).joined(join);
    rows.into_iter().map(words)
}

fn finding_lines<'a>(
    mission: &'a Mission,
    home: &'a Home,
    width: usize,
) -> impl Iterator<Item = Line> + 'a {
    mission.findings.iter().flat_map(move |entry| {
        let to = entry
            .mission
            .as_deref()
            .filter(|id| by_id(home, id).is_some());
        let tone = if to.is_some() {
            Tone::Changed
        } else {
            Tone::Text
        };
        words_in(tone, flow(&entry.text, width, 0)).map(move |mut line| {
            line.tap = to.map(|id| Tap(format!("reveal {id}")));
            line
        })
    })
}

/// Work belongs to the mission, even when a session has the same id.
fn work(mission: &Mission, home: &Home, width: usize) -> Vec<Line> {
    use vapor_proto::work::Subject;
    let cards = home
        .work
        .iter()
        .filter(|card| matches!(&card.owner, Subject::Mission(id) if id == &mission.id));
    crate::work::unavailable(&home.work_status, &Subject::Mission(mission.id.clone()))
        .unwrap_or_else(|| crate::work::details(cards, width))
        .into_iter()
        .map(|(tone, text, join)| under(vec![Piece::new(tone, text)]).joined(join))
        .collect()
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
    // On a phone, the time and author would leave only a few cells for the entry.
    let column = if cx.tiles && cx.narrow() { 2 } else { LOG };
    let width = usize::from(cx.width.saturating_sub(column));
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
        if column == 2 {
            lines.push(under(std::mem::take(&mut head)));
        }
        let tone = voice(entry);
        for row in markdown::preview(&entry.text, width, ENTRY, tone) {
            let indent = if head.is_empty() { column } else { 2 };
            let mut left = std::mem::take(&mut head);
            let label = left.len();
            left.extend(row.left);
            lines.push(Line {
                indent,
                join: row.join,
                label,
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

/// A turn can finish after a report arrived without having seen it.
pub fn status_heading(summary: &MissionSummary) -> &'static str {
    if summary.earlier.is_some() {
        "Status without these reports"
    } else {
        "Status without this report"
    }
}

/// [missions.list] Keep the source and the time attached to a report,
/// including when a later note pushes it past the visible log.
pub fn report_heading(report: &MissionReport, now: Secs) -> String {
    let kind = if report.kind == EntryKind::Problem {
        "problem"
    } else {
        "result"
    };
    format!(
        "{} {kind} #{} · {}",
        report.by,
        report.seq,
        age(now, report.at)
    )
}

/// [missions.list] The recorded step is evidence of a plan. It cannot
/// prove that a worker started, a wait ended, or the whole brief is met.
pub fn progress_lines(summary: &MissionSummary, now: Secs) -> Vec<String> {
    let mut lines = Vec::new();
    if summary.incomplete {
        lines.push("History incomplete. New reports may be missing.".into());
    }
    if let Some(review) = &summary.review {
        let note = review.seq.map(|n| format!(" #{n}")).unwrap_or_default();
        let covered = if review.read_through == 0 {
            String::new()
        } else {
            format!(" · read through #{}", review.read_through)
        };
        lines.push(format!(
            "Manager review{note} · {}{covered}",
            age(now, review.at)
        ));
        if summary.incomplete {
            lines.push(format!(
                "Last reviewed status · {}",
                one_line(&review.headline)
            ));
        }
    }
    let Some(p) = &summary.objectives else {
        return lines;
    };
    lines.push(format!(
        "Objectives · {} done · {} left",
        p.done, p.remaining
    ));
    let mut notes = Vec::new();
    if p.waiting != 0 {
        notes.push(format!("{} waiting", p.waiting));
    }
    if p.uncertain != 0 {
        notes.push(format!("{} to verify", p.uncertain));
    }
    if !notes.is_empty() {
        lines.push(notes.join(" · "));
    }
    if let Some(step) = &p.step {
        if !step.evidence.is_empty() {
            lines.push(format!(
                "Evidence for {} · {} · {}",
                one_line(&step.key),
                age(now, step.changed_at),
                one_line(&step.evidence)
            ));
        }
        lines.push(format!(
            "Next for {} · {}",
            one_line(&step.key),
            one_line(&step.next)
        ));
        if step.unchanged >= 2 {
            lines.push(format!(
                "Same evidence for {} manager checks",
                step.unchanged
            ));
        }
    }
    lines
}

fn status_lines(mission: &Mission, status: &str, width: usize, now: Secs) -> Vec<Line> {
    let mut lines = Vec::new();
    if mission.summary.status_first {
        lines.extend(tiles::prose(status, width, usize::MAX, Tone::Text));
    }
    for report in mission.summary.reports() {
        let tone = if report.kind == EntryKind::Problem {
            Tone::Caution
        } else {
            Tone::Dim
        };
        lines.push(under(vec![Piece::new(
            tone,
            cut(&report_heading(report, now), width),
        )]));
        lines.extend(tiles::prose(&report.text, width, 3, Tone::Text));
    }
    if !mission.summary.status_first {
        if mission.summary.latest.is_some() && !mission.status.is_empty() {
            lines.push(under(vec![Piece::new(
                Tone::Dim,
                status_heading(&mission.summary),
            )]));
        }
        lines.extend(tiles::prose(status, width, usize::MAX, Tone::Text));
    }
    for text in progress_lines(&mission.summary, now) {
        lines.extend(words_in(Tone::Dim, flow(&text, width, 0)));
    }
    lines
}

/// [missions.stop] A receiving mission can verify a repair after the
/// manager's final line. Keep the dated report in the details.
fn list_status(mission: &Mission, cx: &Cx) -> String {
    if mission.summary.incomplete {
        return "History incomplete. Check the log.".into();
    }
    if mission.state == MissionState::Done
        && !active(mission)
        && let Some(counts) = mission.findings.first()
    {
        return one_line(&counts.text);
    }
    let show_update = matches!(mission.state, MissionState::Resting | MissionState::Working)
        || (mission.state == MissionState::Done && active(mission))
        || (mission.state == MissionState::Paused
            && mission.report_pause.is_some()
            && !mission.failed);
    if show_update && let Some(report) = &mission.summary.latest {
        // A result cannot override a failed required check.
        if let Some(checks) = &mission.checks
            && checks.problem.is_some()
        {
            return one_line(&checks.summary());
        }
        if mission.summary.status_first {
            return status(mission);
        }
        let problem = if report.kind == EntryKind::Problem {
            " problem"
        } else {
            ""
        };
        let earlier = if report.kind == EntryKind::Result && mission.summary.earlier.is_some() {
            if cx.narrow() {
                " + problem"
            } else {
                " · earlier problem"
            }
        } else {
            ""
        };
        return format!(
            "{}{problem} {}{earlier} · {}",
            report.by,
            age(cx.now, report.at),
            one_line(&report.text)
        );
    }
    status(mission)
}

/// The manager's line, or the start of the brief until there is one.
fn status(mission: &Mission) -> String {
    let line = |text: &str| {
        tiles::plain(text)
            .lines()
            .find(|s| !s.trim().is_empty())
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    line(&mission.status)
        .or_else(|| line(brief(mission)))
        .unwrap_or_default()
}

/// The brief. The title of a new mission is its first line, which isn't here again.
fn brief(mission: &Mission) -> &str {
    let text = mission.brief.trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let bare = |line: &str| one_line(line.trim_start_matches(['#', '-', '*', ' ', '\t']));
    let again = bare(first) == bare(&mission.title);
    if again { rest.trim_start() } else { text }
}

fn one_line(text: &str) -> String {
    let text = tiles::plain(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn open_session(id: &str) -> Did {
    Did::And(Then::Ask(HomeRequest::Open {
        session: id.into(),
        from: None,
        need: None,
    }))
}

impl Missions {
    /// Which missions show, and how many rows each one takes: two where every mission can have
    /// two. In a small pane, these are the first ones and the highlighted one. That depends on
    /// how many there are and never on what they say, so nothing moves by itself.
    fn shown(&self, missions: &[&Mission], cx: &Cx) -> (usize, Vec<usize>) {
        let all = missions.len();
        if cx.tiles {
            return (2, (0..all).collect());
        }
        // The open list can have the rows of all the other parts. The details of one mission
        // leave the others as they are, unless nobody says how many rows there are.
        let (open, room) = match cx.room {
            Some(room) => (self.open, room),
            None => (self.open(), 0),
        };
        let room = usize::from(if open { room.max(cx.rows) } else { room });
        let each = if 2 * all <= room { 2 } else { 1 };
        if open || all <= room {
            return (each, (0..all).collect());
        }
        if room < 2 {
            return (each, Vec::new());
        }
        // The last row says how many more there are.
        let last = room - 2;
        let at = missions.iter().position(|m| self.chosen() == Some(&m.id));
        let at = at.map_or(last, |at| at.max(last));
        (each, (0..last).chain([at]).collect())
    }

    /// Every row that can have the highlight, from top to bottom.
    fn rows(&self, home: &Home, cx: &Cx) -> Vec<Row> {
        let missions = in_order(home, false);
        let archived = in_order(home, true);
        let (_, shown) = self.shown(&missions, cx);
        let mission = |m: &Mission| {
            let mut rows = vec![Row::Mission(m.id.clone())];
            if self.shows_more(m) {
                let workers = open_workers(m, home).into_iter();
                rows.extend(workers.map(|s| Row::Worker(m.id.clone(), s.id.clone())));
            }
            rows
        };
        let mut rows = Vec::new();
        // The way to the archived ones, and to all of them where none shows.
        if shown.is_empty() || !archived.is_empty() {
            rows.push(Row::Head);
        }
        rows.extend(shown.iter().flat_map(|n| mission(missions[*n])));
        if !shown.is_empty() && shown.len() < missions.len() {
            rows.push(Row::Rest);
        }
        if (self.open || cx.tiles) && !archived.is_empty() {
            if !cx.tiles {
                rows.push(Row::Archived);
            }
            if self.archived {
                rows.extend(archived.into_iter().flat_map(mission));
            }
        }
        rows
    }

    /// The mission that the highlighted row belongs to.
    fn chosen(&self) -> Option<&str> {
        match &self.at {
            Row::Mission(id) | Row::Worker(id, _) => Some(id),
            Row::Head | Row::Rest | Row::Archived => None,
        }
    }

    fn shows_more(&self, mission: &Mission) -> bool {
        self.more && self.chosen() == Some(&mission.id)
    }

    fn go(&mut self, home: &Home, cx: &Cx, index: usize) {
        let rows = self.rows(home, cx);
        self.index = index.min(rows.len() - 1);
        let to = rows[self.index].clone();
        self.go_to(to, home, cx);
    }

    fn go_to(&mut self, row: Row, home: &Home, cx: &Cx) {
        let old = self.chosen().map(str::to_owned);
        self.at = row;
        self.action = Action::Open;
        if old.as_deref() != self.chosen() {
            self.more = false;
            self.resume_brief = false;
        }
        // The rows of the mission above may have gone away, so this one moved up.
        self.find(home, cx);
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

    /// The grid scrolls to the newest archived mission when the heading opens it.
    fn toggle_archive(&mut self, home: &Home, cx: &Cx) {
        if self.archived {
            self.fold(home, cx);
        } else if let Some(first) = in_order(home, true).first() {
            self.archived = true;
            self.go_to(Row::Mission(first.id.clone()), home, cx);
        }
    }

    /// Gives every mission a row. Where they all have one, the person looks for the archived
    /// ones.
    fn unfold(&mut self, home: &Home, cx: &Cx) {
        let missions = in_order(home, false);
        let (_, shown) = self.shown(&missions, cx);
        let hidden = (0..missions.len()).find(|nth| !shown.contains(nth));
        let row = match hidden {
            Some(nth) => Row::Mission(missions[nth].id.clone()),
            None if in_order(home, true).is_empty() => return self.go(home, cx, 0),
            None => Row::Archived,
        };
        self.open = true;
        self.archived |= hidden.is_none();
        self.go_to(row, home, cx);
    }

    /// Goes back to the short form. The highlight stays on its mission.
    fn fold(&mut self, home: &Home, cx: &Cx) {
        let at = self.chosen().map(|id| Row::Mission(id.into()));
        *self = Self {
            at: at.unwrap_or_default(),
            ..Self::default()
        };
        self.find(home, cx);
    }

    /// With two rows, a title has nearly the whole width, and nobody needs to read it twice.
    fn is_whole(&self, mission: &Mission, home: &Home, cx: &Cx) -> bool {
        let title = Piece::new(Tone::Title, one_line(&mission.title));
        mission.state != MissionState::Archived
            && self.shown(&in_order(home, false), cx).0 == 2
            && titled(mission, home, cx).left.contains(&title)
    }

    /// All rows of a mission. `scale` is there when each one takes two.
    fn item(
        &self,
        mission: &Mission,
        first: Line,
        scale: Option<Scale>,
        home: &Home,
        cx: &Cx,
    ) -> Vec<Line> {
        let id = mission.id.as_str();
        let more = self.shows_more(mission);
        let mut lines = vec![first];
        lines[0].marked = cx.focused && self.at == Row::Mission(id.into());
        if let Some(scale) = scale {
            // The details begin with the same words, and there they are whole.
            let words = if more && !cx.tiles {
                String::new()
            } else {
                list_status(mission, cx)
            };
            let below = below(mission, scale, &words, cx, more);
            lines.extend(Some(below).filter(|row| !more || !row.left.is_empty()));
        }
        if more {
            lines.extend(self.details(mission, home, cx));
        }
        for line in &mut lines {
            line.key = id.into();
            let tap = || Tap(format!("mission {id}"));
            line.tap.get_or_insert_with(tap);
        }
        lines
    }

    fn detail_width(cx: &Cx) -> usize {
        usize::from(cx.width).saturating_sub(2).min(LONGEST)
    }

    fn details(&self, mission: &Mission, home: &Home, cx: &Cx) -> Vec<Line> {
        let width = Self::detail_width(cx);
        let findings = finding_lines(mission, home, width);
        if cx.tiles {
            let mut lines = self.actions(mission, cx, home);
            lines.extend(findings);
            lines.extend(self.workers(mission, home, cx));
            return lines;
        }
        let brief = brief(mission);
        let (status, brief) = if one_line(&mission.status).is_empty() {
            brief.split_once('\n').unwrap_or((brief, ""))
        } else {
            (mission.status.as_str(), brief)
        };
        let mut lines = status_lines(mission, status, width, cx.now);
        // Keep every action within reach even with several long work descriptions.
        let work = work(mission, home, width);
        let has_work = !work.is_empty() || !mission.findings.is_empty();
        if has_work {
            lines.extend(self.actions(mission, cx, home));
            lines.extend(findings);
            lines.extend(work);
        }
        lines.extend(tiles::prose(brief, width, BRIEF, Tone::Dim));
        lines.extend(facts(mission, width, cx));
        lines.extend(self.workers(mission, home, cx));
        lines.extend(
            mission
                .waiting
                .iter()
                .map(|words| under(vec![waits(words)])),
        );
        // The newest entry often is the status, which stands above.
        let newest = mission.log.first().map(|entry| one_line(&entry.text));
        let known = newest.is_some_and(|text| text == one_line(status));
        for entry in mission.log.iter().skip(known.into()).take(NEWEST) {
            let mut head = format!("{:<4} ", age(cx.now, entry.at));
            // In a narrow pane, the words need all the room.
            if cx.width >= ROOMY {
                head += &format!("{:<9} ", cut(&entry.by, 9));
            }
            let room = width.saturating_sub(head.width());
            let mut left = vec![Piece::new(Tone::Dim, head)];
            if let Some(line) = markdown::preview(&entry.text, room, 1, voice(entry)).pop() {
                left.extend(line.left);
            }
            lines.push(under(left));
        }
        if !has_work {
            lines.extend(self.actions(mission, cx, home));
        }
        lines
    }

    fn workers(&self, mission: &Mission, home: &Home, cx: &Cx) -> Vec<Line> {
        let id = mission.id.as_str();
        let mut lines = Vec::new();
        for session in open_workers(mission, home) {
            let title = Piece::new(Tone::Text, session.title.as_str());
            let mut line = under(vec![
                tiles::sign(session, home),
                Piece::new(Tone::Text, " "),
                title,
            ]);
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
            lines.push(line);
        }
        lines
    }

    /// The pills, in as many rows as they need.
    fn actions(&self, mission: &Mission, cx: &Cx, home: &Home) -> Vec<Line> {
        let id = mission.id.as_str();
        let width = Self::detail_width(cx);
        let marked = cx.focused && self.at == Row::Mission(id.into());
        let pills = Action::available(mission, home, cx.now).map(|action| {
            let on = marked && action == self.action;
            let tone = if on { Tone::On } else { Tone::Text };
            Piece::tap(tone, action.word(), format!("action {} {id}", action.key()))
        });
        let mut rows = pill_rows(pills.collect(), width, false);
        for row in &mut rows {
            row.indent = 2;
        }
        rows
    }

    /// The action this many places to the right of the highlighted one.
    fn beside(&self, id: &str, places: isize, home: &Home, now: Secs) -> Action {
        let Some(mission) = by_id(home, id) else {
            return self.action;
        };
        let actions = Action::available(mission, home, now).collect::<Vec<_>>();
        let at = actions.iter().position(|action| *action == self.action);
        let to = at.unwrap_or(0).saturating_add_signed(places);
        actions
            .get(to)
            .copied()
            .unwrap_or_else(|| self.action.after(mission, home, now))
    }
}

fn carry_out(id: &str, action: Action) -> Did {
    match action {
        Action::Open => open_session(id),
        Action::View => Did::And(Then::View(vapor_proto::views::Subject::Mission(id.into()))),
        Action::Set(act) => Did::And(Then::Ask(HomeRequest::Mission { id: id.into(), act })),
    }
}

fn by_id<'a>(home: &'a Home, id: &str) -> Option<&'a Mission> {
    home.missions.iter().find(|m| m.id == id)
}

/// A request can outlive its mission's row in the feed.
pub(crate) fn can_show(id: &str, home: &Home, now: Secs) -> bool {
    any(home, now) && by_id(home, id).is_some()
}

impl Part for Missions {
    fn head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        if !any(home, cx.now) {
            return None;
        }
        let archived = in_order(home, true).len();
        let missions = in_order(home, false);
        let active = missions.iter().filter(|m| active(m)).count();
        let complete = missions
            .iter()
            .filter(|m| m.state == MissionState::Done && !self::active(m))
            .count();
        let paused = missions.len() - active - complete;
        let count = |n, word| (n > 0).then(|| Token::new(Tone::Dim, format!("{n} {word}")));
        let complete = count(complete, "complete").map(|words| match active + paused {
            0 => words,
            _ => words.or(9, ""),
        });
        // A row of the list says so too.
        let paused = count(paused, "paused").map(|words| match active {
            0 => words,
            _ => words.or(10, ""),
        });
        let archived = count(archived, "archived").map(|words| words.or(20, "").tap("archived"));
        let left = count(active, "active")
            .into_iter()
            .chain(paused)
            .chain(complete)
            .collect();
        let head = Head::of(Which::Missions).left(left);
        Some(head.right(archived.into_iter().collect()).tap("count"))
    }

    fn tiles(&self, home: &Home, cx: &Cx) -> Tiles {
        if !cx.tiles || !any(home, cx.now) {
            return Tiles::default();
        }
        let mut groups = Vec::new();
        for archived in [false, true]
            .into_iter()
            .filter(|archived| !archived || self.archived)
        {
            let missions = in_order(home, archived);
            if missions.is_empty() {
                continue;
            }
            let name = archived.then(|| {
                let mut line = Line::heading("archived", format!("{} archived", missions.len()));
                line.tap = Some(Tap("archived".into()));
                line
            });
            groups.push(Group {
                name,
                items: missions.iter().map(|m| m.id.clone()).collect(),
                ..Group::default()
            });
        }
        Tiles {
            groups,
            at: self.chosen().map(str::to_owned),
            ..Tiles::default()
        }
    }

    fn tile(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(mission) = by_id(home, key) else {
            return Vec::new();
        };
        let mut lines = vec![titled(mission, home, cx), update(mission, home, cx)];
        for line in &mut lines {
            line.key = key.into();
            line.tap = Some(Tap(format!("mission {key}")));
        }
        lines
    }

    fn go_to(&mut self, key: &str, home: &Home, cx: &Cx) {
        if let Some(mission) = by_id(home, key) {
            self.go_to(Row::Mission(mission.id.clone()), home, cx);
        } else if key == HEAD
            && home
                .missions
                .iter()
                .any(|m| m.state == MissionState::Archived)
        {
            self.go_to(Row::Head, home, cx);
        }
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        if !any(home, cx.now) {
            return Vec::new();
        }
        let missions = in_order(home, false);
        let (each, shown) = self.shown(&missions, cx);
        // All of them make the columns, so nothing moves when the list opens.
        let scale = Scale {
            digits: missions
                .iter()
                .filter_map(|m| week(m))
                .map(|n| few(n).len())
                .max()
                .unwrap_or(0),
            ..Scale::bars(home)
        };
        let (mut rows, two) = match each {
            2 => (
                missions.iter().map(|m| titled(m, home, cx)).collect(),
                Some(scale),
            ),
            _ => (table(&missions, scale, home, cx), None),
        };
        // A blank row extends the tap area of the line above it on a phone.
        let space = cx.narrow()
            && cx
                .room
                .is_some_and(|room| usize::from(room.min(cx.rows)) >= 3 * missions.len());
        let mut lines = Vec::new();
        for nth in &shown {
            if space && !lines.is_empty() {
                lines.push(Line::blank());
            }
            let row = std::mem::take(&mut rows[*nth]);
            lines.extend(self.item(missions[*nth], row, two, home, cx));
        }
        if !shown.is_empty() && shown.len() < missions.len() {
            let words = format!("↓ {} more", missions.len() - shown.len());
            let mut line = Line::new("rest", vec![Piece::new(Tone::Dim, words)]);
            line.marked = cx.focused && self.at == Row::Rest;
            line.tap = Some(Tap("rest".into()));
            lines.push(line);
        }
        let archived = in_order(home, true);
        if !self.open || archived.is_empty() {
            return lines;
        }
        let sign = if self.archived { "▾" } else { "▸" };
        let words = format!("{sign} {} archived", archived.len());
        let mut line = Line::new("archived", vec![Piece::new(Tone::Dim, words)]);
        line.marked = cx.focused && self.at == Row::Archived;
        line.tap = Some(Tap("fold".into()));
        lines.push(line);
        if self.archived {
            // One row says enough about each of these.
            for (mission, row) in archived
                .iter()
                .zip(table(&archived, Scale::default(), home, cx))
            {
                lines.extend(self.item(mission, row, None, home, cx));
            }
        }
        lines
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        let does = |words: &str| vec![Token::new(Tone::Dim, format!("↵ {words}")).or(60, "↵")];
        let mission = self.chosen().and_then(|id| by_id(home, id));
        let Some(mission) = mission else {
            let all = in_order(home, false).len();
            let does = match self.at {
                Row::Archived if self.archived => does("hide archived"),
                Row::Head if cx.tiles && self.archived => does("hide archived"),
                Row::Head if self.open => does("show less"),
                Row::Rest => does("show all"),
                Row::Head if self.rows(home, cx).len() <= all => does("show all"),
                _ => does("show archived"),
            };
            return Foot {
                left: Vec::new(),
                right: does,
            };
        };
        let does = match (&self.at, self.action) {
            (Row::Worker(..), _) => does("open session"),
            _ if !self.more => does("details"),
            (_, action) if !Action::available(mission, home, cx.now).any(|a| a == action) => {
                Vec::new()
            }
            (_, action) => does(&action.word().trim().to_lowercase()),
        };
        let mut left = Vec::new();
        let title = one_line(&mission.title);
        if !self.is_whole(mission, home, cx) {
            // Everything else gives way before a cell of it does.
            let least = title.width().min(usize::from(cx.width).saturating_sub(3));
            left.push(Token::title(Tone::Text, title, least));
        }
        left.push(Token::new(Tone::Dim, tiles::folder(&mission.folder)).or(50, ""));
        let [every, next] = often(mission, cx);
        left.extend(
            every
                .or(next)
                .map(|words| Token::new(Tone::Dim, words).or(40, "")),
        );
        left.push(Token::new(Tone::Dim, models(mission)).or(10, ""));
        left.extend(used(mission).map(|(week, all)| {
            let words = Token::new(Tone::Dim, format!("{week}, {all}"));
            words.or(20, week).or(30, "")
        }));
        Foot { left, right: does }
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if key.ctrl || key.alt || !any(home, cx.now) {
            return Did::Pass;
        }
        // The pane may have another size since the last key.
        self.find(home, cx);
        if self.more
            && !key.shift
            && matches!(key.code, Code::Up | Code::Down)
            && let Row::Mission(id) = &self.at
            && let Some(mission) = by_id(home, id)
            && let Some(next) = ChoiceRows::new(&self.actions(mission, cx, home)).step(key.code)
            && let Some(action) = Action::available(mission, home, cx.now).nth(next)
        {
            self.action = action;
            return Did::Done;
        }
        let rows = self.rows(home, cx);
        let last = rows.len() - 1;
        let (each, _) = self.shown(&in_order(home, false), cx);
        let page = (usize::from(cx.rows) / each).max(1);
        match (key.code, self.at.clone()) {
            // Stay inside the detail until the person goes back to the grid.
            (Code::Up, Row::Mission(_)) | (Code::Right, Row::Worker(..))
                if cx.tiles && self.more =>
            {
                return Did::Done;
            }
            (Code::Down, _)
                if cx.tiles
                    && self.more
                    && !matches!(rows.get(self.index + 1), Some(Row::Worker(..))) =>
            {
                return Did::Done;
            }
            (Code::Up, _) if self.index == 0 => return Did::Pass,
            (Code::Down, _) if self.index == last => return Did::Pass,
            (Code::Up, _) => self.go(home, cx, self.index - 1),
            (Code::Down, _) => self.go(home, cx, self.index + 1),
            (Code::Enter | Code::Right, Row::Mission(_)) if !self.more => self.more = true,
            (Code::Enter, Row::Mission(id)) => {
                if let Some(mission) = by_id(home, &id)
                    && Action::available(mission, home, cx.now).any(|a| a == self.action)
                {
                    return carry_out(&id, self.action);
                }
                return Did::Done;
            }
            (Code::Enter, Row::Worker(_, session)) => return open_session(&session),
            (Code::Enter, Row::Head) if cx.tiles => self.toggle_archive(home, cx),
            (Code::Enter, Row::Head) if self.open => self.fold(home, cx),
            (Code::Enter, Row::Head | Row::Rest) => self.unfold(home, cx),
            (Code::Enter, Row::Archived) => self.archived = !self.archived,
            // In a wide pane, Right goes on to the sessions beside this.
            (Code::Right, Row::Head) if cx.tiles || self.open => return Did::Pass,
            (Code::Right, Row::Head | Row::Rest) => self.unfold(home, cx),
            (Code::Right, Row::Archived) => self.archived = true,
            (Code::Left, Row::Archived) => self.archived = false,
            (Code::Right, Row::Mission(id)) => self.action = self.beside(&id, 1, home, cx.now),
            (Code::Left, Row::Mission(id)) if self.action != Action::Open => {
                self.action = self.beside(&id, -1, home, cx.now);
            }
            (Code::Left | Code::Esc, Row::Mission(id) | Row::Worker(id, _)) if self.more => {
                self.more = false;
                self.go_to(Row::Mission(id), home, cx);
            }
            (Code::Esc, _) if cx.tiles && self.archived => self.fold(home, cx),
            (Code::PageUp | Code::PageDown, _)
                if self.more && (cx.tiles || cx.beside.is_some()) =>
            {
                return Did::Pass;
            }
            _ if !self.open => return Did::Pass,
            (Code::PageUp, _) => self.go(home, cx, self.index.saturating_sub(page)),
            (Code::PageDown, _) => self.go(home, cx, self.index + page),
            (Code::Home, _) => self.go(home, cx, 0),
            (Code::End, _) => self.go(home, cx, last),
            (Code::Esc, _) => self.fold(home, cx),
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if !any(home, cx.now) {
            return Did::Pass;
        }
        match tap.0.split_once(' ').unwrap_or((&tap.0, "")) {
            ("count" | "archived", _) if cx.tiles => self.toggle_archive(home, cx),
            ("count", _) if self.open => self.fold(home, cx),
            ("count" | "rest", _) => self.unfold(home, cx),
            ("archived", _) => {
                (self.open, self.archived) = (true, true);
                self.go_to(Row::Archived, home, cx);
            }
            ("fold", _) => {
                self.archived = !self.archived;
                self.go_to(Row::Archived, home, cx);
            }
            ("reveal", id) => {
                let Some(mission) = by_id(home, id) else {
                    return Did::Done;
                };
                // Needs you can point past the folded rows, even when there is no chat.
                self.open = true;
                self.archived |= mission.state == MissionState::Archived;
                self.go_to(Row::Mission(id.into()), home, cx);
                self.more = true;
            }
            ("details" | "mission", id) if by_id(home, id).is_some() => {
                self.go_to(Row::Mission(id.into()), home, cx);
                self.more = !self.more;
            }
            ("open", id) => return open_session(id),
            ("action", of) => {
                let (key, id) = of.split_once(' ').unwrap_or_default();
                let Some(mission) = by_id(home, id) else {
                    return Did::Done;
                };
                let action =
                    Action::available(mission, home, cx.now).find(|action| action.key() == key);
                return action.map_or(Did::Done, |action| carry_out(id, action));
            }
            _ => {}
        }
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        match from {
            From::Tab if self.at != Row::Head => {
                self.more = self.resume_brief;
                self.action = Action::Open;
                self.find(home, cx);
            }
            From::Tab | From::Above => {
                self.go(home, cx, 0);
                // The way to the archived ones is one row up from here.
                if self.at == Row::Head {
                    self.go(home, cx, 1);
                }
            }
            From::Below => self.go(home, cx, usize::MAX),
        }
    }

    fn leave(&mut self) {
        // Only a tab switch can restore the brief. A list visit starts with inspection.
        self.resume_brief = self.more;
        self.more = false;
        self.action = Action::Open;
        if let Row::Worker(id, _) = &self.at {
            self.at = Row::Mission(id.clone());
        }
    }

    fn open(&self) -> bool {
        self.open || self.more
    }

    fn inspected(&self) -> Option<&str> {
        self.chosen().filter(|_| self.more)
    }

    /// The title, and what the mission does, as in its row.
    fn preview_head(&self, key: &str, home: &Home, cx: &Cx) -> Option<Head> {
        let mission = by_id(home, key)?;
        let title = one_line(&mission.title);
        let mut left = Vec::new();
        let mut least = usize::from(Head::room(cx.width)).saturating_sub(DOES);
        if self.shows_more(mission) {
            left.push(Token::new(Tone::Changed, "‹ Back").tap(format!("details {key}")));
            least = least.saturating_sub(9);
        }
        left.push(Token::title(Tone::Title, &title, title.width().min(least)));
        let head = Head::about(sign(mission, home), left).tap(format!("details {key}"));
        Some(head.right(vec![state(mission, home, cx)]))
    }

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(mission) = by_id(home, key) else {
            return Vec::new();
        };
        let width = usize::from(cx.width).saturating_sub(2);
        let workers = open_workers(mission, home);
        let mut lines = Vec::new();
        if cx.tiles && self.shows_more(mission) {
            lines = self.details(mission, home, cx);
            for row in &mut lines {
                row.marked |= row
                    .left
                    .iter()
                    .any(|piece| matches!(piece, Piece::Text { tone: Tone::On, .. }));
            }
            lines.push(Line::blank());
        }
        // The list and the heading cut a long title, so here is the place to read it.
        let title = Piece::new(Tone::Title, one_line(&mission.title));
        let head = self.preview_head(key, home, cx);
        let head = head.map(|head| head.rows(cx.width, false, false));
        if head.is_some_and(|rows| !rows[0].left.contains(&title)) {
            lines.extend(words_in(
                Tone::Title,
                tiles::begin(&mission.title, width, 3, 0),
            ));
        }
        let status = status_lines(mission, &mission.status, width, cx.now);
        if !status.is_empty() {
            lines.extend(status);
            lines.push(Line::blank());
        }
        if !(cx.tiles && self.shows_more(mission)) {
            lines.extend(finding_lines(mission, home, width));
        }
        lines.extend(work(mission, home, width));
        lines.extend(facts(mission, width, cx));
        lines.push(Line::blank());
        let brief = tiles::prose(brief(mission), width, usize::from(cx.rows / 3), Tone::Dim);
        if !brief.is_empty() {
            lines.extend(brief);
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
        let workers = by_id(home, key).map(|mission| open_workers(mission, home));
        let workers = workers.unwrap_or_default().into_iter();
        workers.map(|worker| worker.id.clone()).collect()
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        if !any(home, cx.now) {
            *self = Self::default();
            return;
        }
        // A mission that was paused elsewhere has other actions now.
        if let Some(mission) = self.chosen().and_then(|id| by_id(home, id)) {
            self.action = self.action.after(mission, home, cx.now);
        }
        self.find(home, cx);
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
