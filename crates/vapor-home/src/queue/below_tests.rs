// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::keys::Parser;
use crate::queue::HIDE;
use proptest::prelude::*;
use std::collections::HashMap;
use vapor_proto::below::part_of_form;
use vapor_proto::home::{Answer, Client, Given, NeedKind, Refusal};
use vapor_vt::VtScreen;

const NOW: Secs = 1_797_962_400;

/// A session with a card below it, and a clock.
struct Pane {
    below: Below,
    keys: Parser,
    ms: u64,
    cols: u16,
}

impl Pane {
    fn new(cols: u16, rows: u16, needs: Vec<Need>) -> Self {
        let mut below = Below::new(Depth::Full, 0);
        below.tick(NOW, 0);
        below.resize(cols, rows, 0);
        let mut pane = Self {
            below,
            keys: Parser::default(),
            ms: 1_000,
            cols,
        };
        pane.set(needs);
        pane.wait();
        pane
    }

    fn set(&mut self, needs: Vec<Need>) {
        self.below.set(needs, self.ms);
        self.below.shown(self.ms);
    }

    fn wait(&mut self) {
        self.ms += HOLD;
    }

    /// Types this, with a pause after each key.
    fn types(&mut self, bytes: &str) -> Vec<HomeRequest> {
        let mut inputs = Vec::new();
        self.keys.feed(bytes.as_bytes(), &mut inputs);
        self.keys.settle(&mut inputs);
        let mut asked = Vec::new();
        for input in inputs {
            asked.extend(self.below.input(input, self.ms));
            self.below.shown(self.ms);
            self.wait();
        }
        asked
    }

    /// The rows as a terminal shows them.
    fn text(&self) -> String {
        let rows = self.below.print();
        let mut screen = VtScreen::new(rows.len().max(1), self.cols.into(), 0);
        for (y, row) in rows.iter().enumerate() {
            screen.feed(format!("\x1b[{};1H{row}", y + 1).as_bytes());
        }
        let lines = screen.visible_lines();
        let lines: Vec<_> = lines.iter().map(|line| line.trim_end()).collect();
        lines.join("\n")
    }

    /// The first cell of this text.
    fn find(&self, words: &str) -> (u16, u16) {
        let text = self.text();
        let found = text.lines().zip(0..).find_map(|(line, row)| {
            let at = line.find(words)?;
            Some((line[..at].chars().count(), row))
        });
        let (col, row) = found.unwrap_or_else(|| panic!("{words:?} is not in {text}"));
        (u16::try_from(col).unwrap(), row)
    }

    /// A click on this text, and what it asks the daemon for.
    fn click(&mut self, on: &str) -> Option<HomeRequest> {
        let (col, row) = self.find(on);
        self.down((col + 2, row), 0);
        self.lifts((col + 2, row), 80)
    }

    /// The button goes up here.
    fn lifts(&mut self, (col, row): (u16, u16), later: u64) -> Option<HomeRequest> {
        self.ms += later;
        let request = self.below.input(Input::Release { col, row }, self.ms);
        self.below.shown(self.ms);
        request
    }

    /// The pointer does this so many milliseconds after the last time. It answers nothing.
    fn points(&mut self, input: Input, later: u64) {
        self.ms += later;
        assert_eq!(self.below.input(input, self.ms), None);
        self.below.shown(self.ms);
    }

    fn down(&mut self, (col, row): (u16, u16), later: u64) {
        self.points(Input::Press { col, row }, later);
    }

    fn drag(&mut self, (col, row): (u16, u16), later: u64) {
        self.points(Input::Drag { col, row }, later);
    }

    fn up(&mut self, (col, row): (u16, u16), later: u64) {
        self.points(Input::Release { col, row }, later);
    }

    /// From the first to the last cell of these words, as a hand does it.
    fn select(&mut self, words: &str) {
        let (col, row) = self.find(words);
        let to = (col + words.chars().count() as u16 - 1, row);
        self.down((col, row), HOLD);
        self.drag(to, 200);
        self.up(to, 50);
        assert_eq!(self.marked(), words, "{}", self.text());
    }

    /// Clicks these words in the line above the question.
    fn tap(&mut self, words: &str, later: u64) {
        let (col, row) = self.find(words);
        assert_eq!(row, 0, "{}", self.text());
        self.down((col + 1, row), later);
        self.up((col + 1, row), 80);
    }

    /// The selected letters, with a bar between two rows.
    fn marked(&self) -> String {
        let text = self.text();
        let rows = self.below.frame.rows.iter().filter_map(|row| {
            let cells: Vec<_> = text.lines().nth(row.y.into())?.chars().collect();
            let cell = |x: u16| cells.get(usize::from(x)).copied().unwrap_or(' ');
            Some(row.selected.clone()?.map(cell).collect::<String>())
        });
        rows.collect::<Vec<_>>().join("|")
    }

    fn copied(&mut self) -> String {
        self.below.copied().unwrap_or_default()
    }

    /// The daemon says this to a request from here.
    fn hears(&mut self, to: &HomeRequest, reply: HomeReply) {
        self.below.reply(to, reply, self.ms);
        self.below.shown(self.ms);
    }

    /// Whether the text cursor stands here.
    fn writes(&self) -> bool {
        self.below.frame.rows.iter().any(|row| row.cursor.is_some())
    }

    /// Whether the keys come here, and how many rows stand here.
    fn stands(&self) -> (bool, u16) {
        (self.below.here(), self.below.height())
    }
}

fn answers(labels: &[&str]) -> Vec<Answer> {
    let answers = labels.iter().enumerate().map(|(n, label)| Answer {
        id: if *label == "Other…" {
            "other".into()
        } else {
            n.to_string()
        },
        label: (*label).into(),
        covers: None,
        opens: false,
    });
    answers.collect()
}

fn need(id: &str, text: &str, reply: Reply) -> Need {
    Need {
        id: id.into(),
        kind: NeedKind::Question,
        from: "Tidy the shared folder".into(),
        client: Some(Client::Codex),
        session: Some("tidy".into()),
        mission: None,
        text: text.into(),
        detail: None,
        held: None,
        care: false,
        unchecked: false,
        failed: false,
        reply,
        since: NOW - 120,
        until: None,
        seen: "1".into(),
    }
}

/// As long as the question that somebody looked for in vain.
fn folders() -> Need {
    let text = "To make room for the next build, which folders may I remove? The archive has \
                three months of old builds that nothing uses, and the test machine takes 32 GB. \
                I can make both again in about an hour.";
    let labels = [
        "Remove builds older than 14 days",
        "Delete the 32 GB test machine",
        "Leave both alone",
        "Other…",
    ];
    need(
        "folders",
        text,
        Reply::Several {
            answers: answers(&labels),
        },
    )
}

fn store() -> Need {
    let labels = ["Redis", "Postgres", "Other…"];
    let reply = Reply::One {
        answers: answers(&labels),
    };
    need("store", "Which store should hold the counters?", reply)
}

/// A third question of the same session.
fn colour() -> Need {
    let reply = Reply::One {
        answers: answers(&["Red", "Blue", "Other…"]),
    };
    need("colour", "Which colour should it have?", reply)
}

/// One answer in each row.
fn long() -> Need {
    let labels = [
        "Keep both of the two folders for another month",
        "Delete the test machine with all of its images",
        "Delete the archive of builds older than 14 days",
        "Other…",
    ];
    let reply = Reply::One {
        answers: answers(&labels),
    };
    need("long", "Which folder may I remove?", reply)
}

fn text(words: &str) -> Need {
    need("name", words, Reply::Text)
}

/// As the daemon sends what a client asks with its own tool.
fn native(id: &str, text: &str, labels: &[&str]) -> Need {
    let reply = Reply::One {
        answers: answers(labels),
    };
    Need {
        seen: format!("question-{id}"),
        until: Some(NOW + 150),
        ..need(id, text, reply)
    }
}

/// One question of a form of two.
fn part(nth: usize) -> Need {
    let text = format!("{}\nWhich one do you want?", part_of_form(nth, 2));
    native(&format!("part-{nth}"), &text, &["Tea", "Coffee", "Other…"])
}

/// Any words, in order, without the line breaks.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn answer(id: &str, given: Given) -> HomeRequest {
    HomeRequest::Answer {
        need: id.into(),
        seen: "1".into(),
        given,
    }
}

fn answer_to(need: &Need, given: Given) -> HomeRequest {
    HomeRequest::Answer {
        need: need.id.clone(),
        seen: need.seen.clone(),
        given,
    }
}

fn later(id: &str) -> HomeRequest {
    HomeRequest::Later { need: id.into() }
}

fn refused(why: Refusal, say: &str) -> HomeReply {
    HomeReply::Refused {
        why,
        say: say.into(),
    }
}

const CTRL_Q: &str = "\x11";
const F6: &str = "\x1b[17~";

fn details() -> Details {
    let mut home = crate::sample::busy();
    let mut session = home.sessions.remove(0);
    session.mission = None;
    session.role = None;
    session.title = "Plan the next release".into();
    session.summary = "Prepared the checklist".into();
    Details {
        session,
        answered: false,
        login_code: "ABC".into(),
        agents: None,
        fuel: vec![],
        limits: vec![],
        live: vec![],
        chapters: home.chapters,
        earlier: 0,
        mission: None,
        mission_needs_you: false,
        log: None,
        assignment: None,
        members: vec![],
        work: vec![],
        work_unavailable: false,
    }
}

// [sessions.live] A saved reply ends the turn, not the open session.
#[test]
fn an_answered_turn_does_not_override_a_watch_or_a_question() {
    use vapor_proto::home::{Place, SessionState, TurnEnd};
    let mut pane = Pane::new(100, 24, vec![]);
    let mut data = details();
    data.session.place = Place::Elsewhere;
    data.session.state = SessionState::Done;
    data.session.turn_end = None;
    pane.below.details(Some(data.clone()), pane.ms);
    assert!(pane.text().contains("Idle"), "{}", pane.text());
    data.answered = true;
    pane.below.details(Some(data.clone()), pane.ms);
    assert!(pane.text().contains("Turn done"), "{}", pane.text());
    assert!(!data.session.finished());
    for end in [TurnEnd::Landing, TurnEnd::Input, TurnEnd::Checking] {
        data.session.turn_end = Some(end);
        pane.below.details(Some(data.clone()), pane.ms);
        let text = pane.text();
        assert!(
            text.contains(end.label()) && !text.contains("Turn done"),
            "{text}"
        );
        assert!(text.contains(crate::tiles::handoff(end).1));
    }
    data.session.state = SessionState::NeedsYou;
    data.session.turn_end = None;
    pane.below.details(Some(data), pane.ms);
    assert!(pane.text().contains("Needs you") && !pane.text().contains("Turn done"));
}

// [sessions.live] [screen.widths] A long title must not make a saved
// reply and an unused prompt look alike.
#[test]
fn an_answered_turn_keeps_its_label_when_the_title_runs_long() {
    use vapor_proto::home::{Place, SessionState};
    for cols in [40, 60, 80, 160] {
        let mut pane = Pane::new(cols, 24, vec![]);
        let mut data = details();
        data.session.place = Place::Elsewhere;
        data.session.client = Client::Codex;
        data.session.state = SessionState::Done;
        data.session.turn_end = None;
        data.session.title = "Check the nightly build ".repeat(10);
        data.session.repository = Some("sample".into());
        data.answered = true;
        pane.below.details(Some(data), pane.ms);
        let text = pane.text();
        for words in [
            "Turn done",
            "Check",
            "sample",
            "Cdx",
            "F6",
            "Prepared the checklist",
        ] {
            assert!(text.contains(words), "{cols} {words} {text}");
        }
    }
}

// [sessions.live] A mission title can come from the whole first line of
// its brief. Keep the name of the action visible above a working chat.
#[test]
fn a_long_mission_title_leaves_room_for_the_details_key() {
    use vapor_proto::home::{Place, Role, SessionState};
    let mut pane = Pane::new(99, 60, vec![]);
    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.title = "Measure startup and record the cold run. ".repeat(7);
    mission.status = "Comparing startup times.".into();
    data.session.repository = Some("work".into());
    data.session.role = Some(Role::Chat);
    data.session.state = SessionState::Working;
    data.mission = Some(mission);
    pane.below.details(Some(data.clone()), pane.ms);
    let text = pane.text();
    for word in ["Mission chat", "F6 Details", "Measure startup", "work"] {
        assert!(text.contains(word), "{word} missing from {text}");
    }
    assert!(text.contains("Comparing startup times."));
    data.session.state = SessionState::Done;
    data.session.place = Place::Elsewhere;
    data.session.turn_end = None;
    data.session.summary = "The builds matched.".into();
    data.answered = true;
    pane.below.details(Some(data), pane.ms);
    let text = pane.text();
    for word in [
        "Mission chat",
        "F6 Details",
        "Turn done",
        "The builds matched.",
    ] {
        assert!(text.contains(word), "{word} missing from {text}");
    }
}

// [sessions.live] A branch by itself is a valid answer to a question.
#[test]
fn a_reply_that_names_the_branch_beats_an_older_chapter() {
    use vapor_proto::home::{Place, SessionState};
    let mut pane = Pane::new(80, 24, vec![]);
    let mut data = details();
    data.session.place = Place::Elsewhere;
    data.session.state = SessionState::Done;
    data.session.turn_end = None;
    data.session.branch = Some("fix/profile".into());
    data.session.summary = "fix/profile".into();
    data.chapters[0].summary = "Looking up the branch".into();
    data.answered = true;
    pane.below.details(Some(data), pane.ms);
    let text = pane.text();
    assert!(
        text.contains("fix/profile") && !text.contains("Looking up"),
        "{text}"
    );
}

// [sessions.live] [screen.widths] An image belongs to the heading alone.
#[test]
fn only_the_summary_has_a_kitty_mark_and_an_indexed_terminal_keeps_its_letters() {
    use crate::theme::{Colors, Rgb};
    for cols in [40, 60, 80] {
        let mut pane = Pane::new(cols, 24, vec![]);
        let mut data = details();
        data.session.client = Client::Codex;
        data.session.repository = Some("sample".into());
        data.session.summary = "Read **two** reports.".into();
        pane.below.details(Some(data), pane.ms);
        for (ink, paper) in [(16, 252), (238, 18)] {
            let colors = Colors {
                ink: Rgb([ink; 3]),
                paper: Rgb([paper; 3]),
            };
            pane.below.terminal(Some(colors), Some(1234));
            let (rows, icon) = pane.below.render();
            assert_eq!(icon, Some(1234));
            assert!(rows[0].contains("48;2;") && rows[0].contains("sample"));
            assert!(rows[0].contains("\x1b_Ga=t,i=1234,") && rows[0].contains("q=2"));
            let mut wall = pictures::tests::Wall::default();
            wall.play(&rows[0]);
            assert_eq!(wall.sent, 1);
            let (x, y, _) = pane.below.mark().unwrap();
            assert_eq!(wall.places(), [(x, y, 2)]);
            assert!(rows[0].contains("C=1") && !rows[0].contains("Cdx"));
            assert!(rows[1].contains("two") && !rows[1].contains("\x1b_G"));
            pane.below.shown(pane.ms);
            pane.types(F6);
            assert_eq!(pane.below.render().1, None);
            pane.types(ESC);
        }
        for depth in [Depth::Few, Depth::None] {
            pane.below.theme.depth = depth;
            pane.below.terminal(None, Some(1234));
            assert_eq!(pane.below.render().1, None);
            assert!(pane.text().contains("Cdx"));
            assert!(!pane.below.print()[0].contains("\x1b_G"));
        }
    }
}

// [sessions.live] [screen.widths]
#[test]
fn the_strip_shares_home_badges_and_saves_the_model_for_details() {
    for cols in [40, 60, 80, 160] {
        let mut data = details();
        data.session.title = "Prepare a release with a title too long for a phone".into();
        data.session.repository = Some("sample".into());
        data.session.branch = Some("main".into());
        data.session.client = Client::Codex;
        data.session.family = None;
        data.session.state = vapor_proto::home::SessionState::Working;
        data.session.launch = Some(vapor_proto::dispatch::Launched {
            client: Client::Codex,
            model: "release-candidate".into(),
            effort: None,
            changed: false,
        });
        let mut pane = Pane::new(cols, 24, vec![]);
        pane.below.details(Some(data.clone()), pane.ms);
        pane.below.shown(pane.ms);
        let text = pane.text();
        for words in ["Prepare", "sample", "Cdx", "F6", "Prepared the checklist"] {
            assert!(text.contains(words), "{cols} {words} {text}");
        }
        assert!(!text.contains("release-candidate"), "{text}");
        pane.wait();
        assert!(pane.click("sample").is_none());
        assert!(pane.below.panel.open);
        assert!(pane.types(ESC).is_empty());
        data.session.summary.clear();
        data.chapters.clear();
        data.live = vec![vapor_proto::home::Live::Doing("Running tests".into())];
        pane.below.details(Some(data.clone()), pane.ms);
        assert!(pane.text().contains("Running tests"));
        data.live.clear();
        pane.below.details(Some(data), pane.ms);
        assert!(
            !pane.text().lines().any(|l| l.trim() == "main"),
            "{}",
            pane.text()
        );
    }
}

// [sessions.live] Show the same watch and background count as the Home tile.
// Neither a watch nor its tap displaces or answers the question below it.
#[test]
fn a_tall_pane_keeps_the_summary_beside_live_work() {
    use vapor_proto::home::{Live, PullState, SessionState};
    let mut pane = Pane::new(100, 32, vec![]);
    let mut data = details();
    data.session.state = SessionState::Working;
    data.live = vec![
        Live::Pull {
            repo: None,
            number: 42,
            state: PullState::Checking,
            passed: 2,
            checks: 5,
        },
        Live::Doing("Running tests".into()),
        Live::Beside(3),
    ];
    pane.below.details(Some(data), pane.ms);
    pane.below.shown(pane.ms);
    let text = pane.text();
    assert_eq!(pane.stands(), (false, 3));
    for words in [
        "Prepared the checklist",
        "PR #42",
        "2/5",
        "Running tests",
        "3 in the background",
    ] {
        assert!(text.contains(words), "{words} missing from {text}");
    }
    pane.wait();
    assert!(pane.click("Running tests").is_none());
    assert!(pane.below.panel.open);
    pane.set(vec![permission()]);
    assert!(pane.types("\r").is_empty());
}

// [sessions.live] A long list of activity must not hide the completed
// reply when the person opens F6. The question controls stay independent.
#[test]
fn the_pane_reader_puts_the_latest_reply_before_activity() {
    use vapor_proto::home::{Live, Place, SessionState};
    for width in [40, 60, 80, 120] {
        let mut pane = Pane::new(width, 20, vec![]);
        let mut data = details();
        data.session.state = SessionState::Done;
        data.session.place = Place::Elsewhere;
        data.session.turn_end = None;
        data.answered = true;
        data.session.summary = "One Linux test failed.".into();
        data.live = vec![Live::Beside(3)];
        data.live.extend((1..13).map(|n| Live::Steps {
            name: format!("Run {n}"),
            done: 3,
            of: 3,
        }));
        pane.below.details(Some(data), pane.ms);
        pane.below.shown(pane.ms);
        assert!(pane.types(F6).is_empty());
        let shown = pane.text();
        assert!(
            shown.contains("Turn done") && shown.contains("One Linux test failed."),
            "{width} {shown}"
        );
        assert!(
            shown.find("failed.").unwrap() < shown.find("running alongside").unwrap(),
            "{shown}"
        );
        assert!(pane.types("\r").is_empty());
    }
}

// [sessions.live] Previous results are context while another turn runs.
#[test]
fn the_pane_reader_keeps_live_work_above_an_older_result() {
    use vapor_proto::home::{Live, SessionState};
    for width in [40, 60, 80, 120] {
        for chapter in [true, false] {
            let mut pane = Pane::new(width, 22, vec![]);
            let mut data = details();
            data.session.state = SessionState::Working;
            data.session.summary.clear();
            let previous = if chapter {
                &mut data.chapters[0].summary
            } else {
                &mut data.session.summary
            };
            *previous = "Tests passed.".into();
            data.live = vec![Live::Doing("Retrying failed checks".into())];
            pane.below.details(Some(data), pane.ms);
            pane.below.shown(pane.ms);
            assert!(pane.types(F6).is_empty());
            let shown = pane.text();
            assert!(
                shown.find("Retrying").unwrap() < shown.find("Tests passed.").unwrap(),
                "{width} {shown}"
            );
        }
    }
}

// [missions.stop] A newer finding takes priority over an earlier manager
// report in the pane as well as in Home.
#[test]
fn the_pane_reader_leads_with_updated_findings() {
    use vapor_proto::home::{FindingLine, MissionState, Role};
    for width in [40, 60, 80, 120] {
        let mut pane = Pane::new(width, 32, vec![]);
        let mut data = details();
        let mut m = crate::sample::busy().missions.remove(0);
        m.id = "mission-id-".repeat(10);
        m.state = MissionState::Done;
        m.next_check = None;
        m.summary = Default::default();
        m.status = "One repair pending.".into();
        m.findings = vec![FindingLine {
            text: "Current findings · 1 verified".into(),
            mission: None,
        }];
        data.session.role = Some(Role::Chat);
        data.session.mission = Some(m.id.clone());
        data.mission = Some(m);
        pane.below.details(Some(data), pane.ms);
        pane.below.shown(pane.ms);
        assert!(pane.types(F6).is_empty());
        let shown = pane.text();
        let result = shown.find("1 verified").unwrap();
        assert_eq!(shown.matches("1 verified").count(), 1, "{shown}");
        assert!(
            result < shown.find("One repair pending.").unwrap(),
            "{shown}"
        );
        assert!(
            shown.find("mission-id").is_none_or(|id| result < id),
            "{shown}"
        );
    }
}

// [sessions.live]
#[test]
fn every_client_can_show_its_model_summary_and_folder_in_its_own_rows() {
    for client in Client::ALL {
        let mut data = details();
        data.session.client = client;
        data.session.family = None;
        data.session.launch = Some(vapor_proto::dispatch::Launched {
            client,
            model: "release-candidate".into(),
            effort: None,
            changed: false,
        });
        data.session.folder = "/work/開発".into();
        data.session.summary = "Reviewed the tests.\nThe last result is green.".into();
        data.live = vec![vapor_proto::home::Live::Doing("Checking the build".into())];
        let mut pane = Pane::new(92, 27, vec![]);
        pane.below.details(Some(data), pane.ms);
        assert!(pane.text().contains("Reviewed the tests."));
        assert!(pane.types("\x1b[57369u").is_empty());
        let text = pane.text();
        for words in [
            client.name(),
            "release-candidate",
            "Checking the build",
            "The last result is green.",
            "/work/開発",
        ] {
            assert!(text.contains(words), "{client:?} {words} {text}");
        }
        assert!(pane.types("\r").is_empty());
        assert!(pane.types(ESC).is_empty());
        assert!(!pane.below.here());
    }
}

// [sessions.live]
#[test]
fn the_summary_expands_and_scrolls_without_taking_an_answer() {
    for cols in [40, 60, 80, 120] {
        let mut pane = Pane::new(cols, 24, Vec::new());
        let mut data = details();
        data.session.summary.push_str(&" more".repeat(500));
        data.session.summary.push_str(" last-line");
        data.session.branch = Some("release/next".into());
        assert!(pane.below.details(Some(data.clone()), pane.ms));
        pane.below.shown(pane.ms);
        assert_eq!(pane.stands(), (false, 2));
        assert!(pane.text().contains("F6"), "{}", pane.text());
        assert!(pane.text().contains("Prepared the checklist"));
        assert!(!pane.below.details(Some(data.clone()), pane.ms));
        assert!(pane.types(F6).is_empty());
        assert!(pane.below.here());
        assert!(pane.below.height() > 4);
        let mut all = String::new();
        for _ in 0..12 {
            all.push_str(&pane.text());
            assert!(pane.types("\x1b[6~").is_empty());
        }
        for text in ["Prepared", "last-line", "release/next", "ABC"] {
            assert!(all.contains(text), "{cols} {text} {all}");
        }
        assert!(pane.types("\t").is_empty());
        assert!(pane.text().contains("Chapters"), "{}", pane.text());
        pane.set(vec![permission()]);
        assert!(pane.below.here());
        assert!(pane.types("\r").is_empty());
        assert!(pane.types(CTRL_Q).is_empty());
        assert!(!pane.below.panel.open);
        assert!(pane.below.here());
        assert!(pane.text().contains("Permission"));
        assert!(pane.types(ESC).is_empty());
        assert!(!pane.below.here());
        assert!(pane.text().contains("F6"));
        pane.set(vec![]);
        assert!(pane.types(F6).is_empty());
        pane.below.resize(cols, 7, pane.ms);
        assert_eq!(pane.stands(), (false, 0));
        assert!(pane.below.drops(Key::plain(Code::Enter), pane.ms));
        pane.below.resize(cols, 24, pane.ms + HOLD);
        assert_eq!(pane.stands(), (false, 2));
    }
}

// [sessions.live]
#[test]
fn the_rows_show_the_usage_wait_and_its_reset_time() {
    use vapor_proto::home::SessionState;
    let mut pane = Pane::new(100, 24, vec![]);
    let mut data = details();
    data.session.state = SessionState::WaitingForUsage {
        until: Some(NOW + 600),
    };
    data.limits.push(vapor_proto::below::Limit {
        name: "Weekly".into(),
        left: 0,
        resets: Some(NOW + 600),
    });
    pane.below.details(Some(data), pane.ms);
    assert!(pane.text().contains("in 10m"), "{}", pane.text());
    pane.below.tick(NOW + 120, pane.ms);
    assert!(pane.text().contains("in 8m"), "{}", pane.text());
    pane.types(F6);
    for words in ["Prepared the checklist", "Weekly", "Resets in 8m"] {
        assert!(pane.text().contains(words), "{words} {}", pane.text());
    }
}

// [sessions.live] [missions.fuel] [usage.login] A worker and its
// mission have different meters. A chart belongs on just one page.
#[test]
fn session_and_mission_fuel_stay_on_their_own_pages() {
    use vapor_proto::home::{FuelEvent, FuelHistory, MissionFuel, Role};
    use vapor_proto::work::Subject;

    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.fuel = Some(MissionFuel {
        week: 118,
        all: 250,
        ..MissionFuel::default()
    });
    data.agents = Some(2);
    data.session.mission = Some(mission.id.clone());
    data.session.role = Some(Role::Worker);
    data.fuel = vec![
        FuelHistory {
            subject: Subject::Session(data.session.id.clone()),
            start: NOW - 60,
            step: 60,
            microfuel: vec![1_000_000, 2_000_000],
            partial: true,
            events: vec![(NOW, FuelEvent::Switched)],
        },
        FuelHistory {
            subject: Subject::Mission(mission.id.clone()),
            start: NOW - 6 * 86_400,
            step: 86_400,
            microfuel: vec![0, 2_000_000, 0, 50_000_000, 60_000_000, 0, 6_000_000],
            partial: false,
            events: vec![(NOW, FuelEvent::NeedsYou)],
        },
    ];
    data.mission = Some(mission);
    for cols in [22, 40, 80] {
        let mut pane = Pane::new(cols, 72, vec![]);
        pane.below.details(Some(data.clone()), pane.ms);
        assert!(!pane.text().contains("per bar"));
        assert!(pane.types(F6).is_empty());
        let session = flat(&pane.text());
        for words in [
            "2 agents working on this login",
            "At least 3 fuel",
            "Switched",
            if cols == 22 { "per row" } else { "█" },
        ] {
            assert!(session.contains(words), "{words}\n{session}");
        }
        assert!(!session.contains("118 fuel"));
        assert!(pane.types(RIGHT).is_empty());
        let mission = flat(&pane.text());
        for words in [
            "118 fuel",
            "Needs you",
            if cols == 22 { "Tue" } else { "█" },
        ] {
            assert!(mission.contains(words), "{words}\n{mission}");
        }
        assert!(!mission.contains("Switched"));
        let mut empty = data.clone();
        empty.fuel.clear();
        pane.below.details(Some(empty), pane.ms);
        assert!(!pane.text().contains('█'));
        pane.types(LEFT);
        assert!(!pane.text().contains("per bar") && !pane.text().contains("per row"));
    }
}

// [sessions.live]
#[test]
fn a_chat_opens_its_mission_and_a_worker_opens_its_assignment() {
    for role in [
        vapor_proto::home::Role::Chat,
        vapor_proto::home::Role::Worker,
    ] {
        let mut pane = Pane::new(60, 24, vec![]);
        let mut data = details();
        let mut mission = crate::sample::busy().missions.remove(0);
        mission.title = "Measure startup time".into();
        mission.brief = "Compare each build against the first run.".into();
        mission.waiting = vec!["Waiting on the first run".into()];
        data.session.mission = Some(mission.id.clone());
        data.mission = Some(mission);
        data.session.role = Some(role);
        pane.below.details(Some(data), pane.ms);
        pane.below.shown(pane.ms);
        pane.wait();
        assert_eq!(pane.stands(), (false, 3));
        assert!(pane.click("F6").is_none());
        assert!(pane.below.here(), "{}", pane.text());
        if role == vapor_proto::home::Role::Worker {
            assert!(pane.text().contains("Plan the next release"));
            pane.types(RIGHT);
        }
        assert!(
            pane.text().contains("Compare each build"),
            "{}",
            pane.text()
        );
        pane.types(RIGHT);
        assert!(pane.text().contains("Waiting on the first run"));
        pane.types(F6);
        assert_eq!(pane.stands(), (false, 3));
    }
}

// [sessions.live] [missions.list] The chat previews new reports. A worker
// keeps its own summary, with the same mission available one tab away.
#[test]
fn mission_summary_in_session_details_keeps_both_reports_and_the_next_step() {
    use vapor_proto::home::Role;

    let check = |client, role, cols| {
        let mut pane = Pane::new(cols, 96, vec![]);
        let mut data = details();
        data.session.client = client;
        data.session.family = None;
        let mut missions = crate::sample::busy().missions;
        let mut mission = missions.remove(2);
        mission.summary.objectives = missions[0].summary.objectives.take();
        data.session.mission = Some(mission.id.clone());
        data.session.role = Some(role);
        data.mission = Some(mission.clone());
        pane.below.details(Some(data.clone()), pane.ms);
        let preview = flat(&pane.text());
        if role == Role::Chat {
            assert!(preview.contains("w1"), "{preview}");
            assert!(!preview.contains("Six issues need"), "{preview}");
        } else {
            assert!(preview.contains("Prepared"), "{preview}");
            assert!(!preview.contains("w1"), "{preview}");
        }
        assert!(pane.types(F6).is_empty());
        if role == Role::Worker {
            assert!(pane.types(RIGHT).is_empty());
        }
        let text = flat(&pane.text());
        let mut remaining = text.as_str();
        for words in [
            "scheduled",
            "w1 result #4",
            "Six answered today",
            "w1 problem #3",
            "See log entry 3.",
            "Status without these reports",
            "Six issues need",
            "Next for screen",
        ] {
            remaining = remaining
                .split_once(words)
                .unwrap_or_else(|| panic!("{words} in {text}"))
                .1;
        }

        mission.status = "Manager capacity warning".into();
        mission.summary.status_first = true;
        data.mission = Some(mission.clone());
        pane.below.details(Some(data.clone()), pane.ms);
        let warning = flat(&pane.text());
        let (_, reports) = warning.split_once("Manager capacity warning").unwrap();
        assert!(reports.contains("w1 result #4") && reports.contains("w1 problem #3"));
        assert!(!warning.contains("Status without"));

        mission.summary = Default::default();
        mission.summary.incomplete = true;
        data.mission = Some(mission);
        pane.below.details(Some(data), pane.ms);
        let after = flat(&pane.text());
        assert!(after.contains("History incomplete"), "{after}");
        assert!(!after.contains("w1 result") && !after.contains("Next for screen"));
    };
    for client in Client::ALL {
        for role in [Role::Chat, Role::Worker] {
            for cols in [22, 40, 80, 160] {
                check(client, role, cols);
            }
        }
    }
}

// [sessions.live] [missions.list] No new daemon response arrives just because
// a minute passed. The closed chat can have room for exactly one update.
#[test]
fn mission_summary_ages_in_a_two_line_chat_without_new_input() {
    for client in Client::ALL {
        for rows in [14, 20, 23, 24] {
            let mut pane = Pane::new(100, rows, vec![]);
            let mut data = details();
            let mut mission = crate::sample::busy().missions.remove(2);
            mission.summary.latest.as_mut().unwrap().at = NOW;
            data.session.client = client;
            data.session.family = None;
            data.session.mission = Some(mission.id.clone());
            data.session.role = Some(vapor_proto::home::Role::Chat);
            data.mission = Some(mission);
            pane.below.details(Some(data), pane.ms);
            assert_eq!(pane.stands(), (false, if rows < 24 { 2 } else { 3 }));
            assert!(pane.text().contains("w1 now"), "{}", pane.text());
            pane.below.tick(NOW + 120, pane.ms);
            let after = pane.text();
            assert!(
                after.contains("w1 2m") && !after.contains("w1 now"),
                "{after}"
            );
        }
    }
}

// [sessions.live] [missions.stop] The pane sees only its own controls.
// Withdrawing a worker's question does not resume the mission.
#[test]
fn mission_summary_tracks_a_question_in_another_pane_during_a_pause() {
    use vapor_proto::home::{MissionState, Role};
    for role in [Role::Chat, Role::Worker] {
        let mut pane = Pane::new(100, 48, vec![]);
        let mut data = details();
        let mut mission = crate::sample::busy().missions.remove(2);
        mission.state = MissionState::Paused;
        mission.next_check = None;
        data.session.role = Some(role);
        data.session.mission = Some(mission.id.clone());
        data.mission = Some(mission);
        data.mission_needs_you = true;
        if role == Role::Chat {
            let mut small = Pane::new(100, 14, vec![]);
            small.below.details(Some(data.clone()), small.ms);
            assert!(
                small.text().contains("paused, needs you"),
                "{}",
                small.text()
            );
        }
        pane.below.details(Some(data.clone()), pane.ms);
        assert!(pane.text().contains("paused, needs you"), "{}", pane.text());
        pane.types(F6);
        if role == Role::Worker {
            pane.types(RIGHT);
        }
        assert!(pane.text().contains("paused, needs you"), "{}", pane.text());
        data.mission_needs_you = false;
        pane.below.details(Some(data), pane.ms);
        let after = pane.text();
        assert!(
            after.contains("paused") && !after.contains("paused, needs you"),
            "{after}"
        );
    }
}

// [sessions.live] A title is only a preview of the manager's assignment.
#[test]
fn a_worker_can_read_its_whole_assignment_and_the_other_workers() {
    use vapor_proto::{below::Member, home::Role};

    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.waiting = vec!["w3 waits for w2\nCheck the untested build.".into()];
    data.session.mission = Some(mission.id.clone());
    data.session.role = Some(Role::Worker);
    data.mission = Some(mission);
    data.assignment = Some("Compare every build.\n".repeat(40) + "Include the slowest target.");
    data.members.push(Member {
        id: "other".into(),
        title: "Review the results".into(),
        client: Client::Codex,
        state: data.session.state,
        chat: false,
        assignment: Some("List each failure.\nMention the skipped job.".into()),
    });
    let mut pane = Pane::new(40, 24, vec![]);
    pane.below.details(Some(data), pane.ms);
    pane.below.shown(pane.ms);
    pane.wait();
    pane.types(F6);
    assert!(pane.text().contains("ASSIGNMENT"), "{}", pane.text());
    pane.types("\x1b[F");
    assert!(
        pane.text().contains("Include the slowest target."),
        "{}",
        pane.text()
    );
    pane.types(RIGHT);
    pane.types(RIGHT);
    let text = pane.text();
    assert!(text.contains("Mention the skipped job."), "{text}");
    assert!(text.contains("Check the untested build."), "{text}");
    assert!(!text.contains("Include the slowest target."), "{text}");
}

// [sessions.live]
#[test]
fn an_older_log_page_replaces_only_its_own_text_and_can_go_back() {
    use vapor_proto::{
        below::LogPage,
        home::{LogKind, LogLine},
    };
    let mut pane = Pane::new(80, 26, vec![]);
    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.log = vec![LogLine {
        kind: LogKind::Message,
        at: NOW,
        by: "Manager".into(),
        text: "Latest decision".into(),
    }];
    data.mission = Some(mission);
    data.chapters.clear();
    pane.below.details(Some(data.clone()), pane.ms);
    pane.types(F6);
    pane.wait();
    assert!(pane.click("Log").is_none());
    assert_eq!(pane.below.log_through(), Some(0));
    assert!(pane.text().contains("Loading the log"));
    data.log = Some(LogPage {
        through: 0,
        older: Some(4),
        newer: None,
    });
    pane.below.details(Some(data.clone()), pane.ms);
    pane.below.shown(pane.ms);
    pane.wait();
    assert!(pane.text().contains("Latest decision"));
    assert!(pane.click("Older").is_none());
    assert_eq!(pane.below.log_through(), Some(4));
    assert!(!pane.text().contains("Latest decision"));
    data.mission.as_mut().unwrap().log[0].text = "A newer decision".into();
    pane.below.details(Some(data.clone()), pane.ms);
    assert!(!pane.text().contains("newer decision"));
    let mut older = data.clone();
    older.log = Some(LogPage {
        through: 4,
        older: None,
        newer: Some(0),
    });
    older.mission.as_mut().unwrap().log[0].text = "First decision".into();
    pane.below.details(Some(older), pane.ms);
    assert!(pane.text().contains("First decision"));
    assert!(pane.types("\x1b[5~").is_empty());
    assert_eq!(pane.below.log_through(), Some(0));
    pane.below.details(Some(data), pane.ms);
    assert!(pane.text().contains("A newer decision"));
    assert!(pane.types("\x1b[6~").is_empty());
    assert_eq!(pane.below.log_through(), Some(4));
    pane.types(ESC);
    assert_eq!(pane.below.log_through(), None);
}

// [sessions.live]
#[test]
fn work_wraps_and_leaves_the_reader_when_removed() {
    use vapor_proto::work;
    for cols in [40, 60, 80] {
        let mut pane = Pane::new(cols, 20, vec![]);
        let mut data = details();
        data.chapters.clear();
        let owner = work::Subject::Session(data.session.id.clone());
        data.work.push(work::Card {
            id: 1,
            owner,
            title: "Compare the two builds".into(),
            status: "Ready for review".into(),
            next: format!("{} last step", "Compare the outputs. ".repeat(80)),
        });
        pane.below.details(Some(data.clone()), pane.ms);
        pane.types(F6);
        assert!(pane.types(RIGHT).is_empty());
        assert!(pane.text().contains("Ready for review"), "{}", pane.text());
        pane.types("\x1b[F");
        assert!(
            flat(&pane.text().replace('▕', " ")).contains("last step"),
            "{}",
            pane.text()
        );
        data.work.clear();
        pane.below.details(Some(data.clone()), pane.ms);
        assert!(pane.text().contains("Prepared the checklist"));
        assert!(!pane.text().contains("last step"));
        data.work_unavailable = true;
        pane.below.details(Some(data), pane.ms);
        pane.types(LEFT);
        assert!(pane.text().contains("Work unavailable"));
        assert!(pane.types("\r").is_empty());
    }
}

// [sessions.live]
#[test]
fn a_long_mission_fact_and_a_changed_brief_can_be_read_to_the_end() {
    let mut pane = Pane::new(40, 24, Vec::new());
    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.folder = format!("/work/{}last-folder", "nested/".repeat(30));
    mission.brief = "First brief".into();
    data.session.role = Some(vapor_proto::home::Role::Chat);
    data.session.mission = Some(mission.id.clone());
    data.mission = Some(mission);
    pane.below.details(Some(data.clone()), pane.ms);
    pane.types(F6);
    assert!(pane.text().contains("First brief"));
    data.mission.as_mut().unwrap().brief = "An updated brief\n".repeat(150);
    pane.below.details(Some(data), pane.ms);
    assert!(pane.text().contains("An updated brief"));
    pane.types("\x1b[F");
    let text = pane.text();
    let path = text.split_whitespace().collect::<String>();
    assert!(path.contains("last-folder"), "{text}");
    pane.types("\x1b[H");
    assert!(pane.text().contains("An updated brief"));
}

// [sessions.live] Another assignment starts on its own first line.
#[test]
fn the_reader_leaves_the_previous_mission_and_drops_its_text() {
    let mut pane = Pane::new(80, 24, vec![]);
    let mut data = details();
    let mut mission = crate::sample::busy().missions.remove(0);
    mission.title = "First mission".into();
    mission.brief = "First assignment\n".repeat(40);
    data.session.role = Some(vapor_proto::home::Role::Chat);
    data.session.mission = Some(mission.id.clone());
    data.mission = Some(mission.clone());
    pane.below.details(Some(data.clone()), pane.ms);
    pane.types(F6);
    pane.types("\x1b[F");
    assert!(!pane.text().contains("First mission"));
    mission.id = "another".into();
    mission.title = "New mission".into();
    mission.brief = "New assignment\n".repeat(40);
    data.session.mission = Some(mission.id.clone());
    data.mission = Some(mission);
    pane.below.details(Some(data.clone()), pane.ms);
    let text = pane.text();
    assert!(
        text.contains("New mission") && !text.contains("First assignment"),
        "{text}"
    );
    data.session.role = None;
    data.session.mission = None;
    data.mission = None;
    pane.below.details(Some(data), pane.ms);
    let text = pane.text();
    assert!(
        text.contains("Plan the next release") && !text.contains("New mission"),
        "{text}"
    );
}

// [sessions.live] Anchoring the question at the bottom must leave a
// usable client, including when the reader opens in a short split.
#[test]
fn the_question_and_reader_share_even_a_short_pane() {
    for cols in [21, 22, 28, 40, 60, 80, 120] {
        for rows in [7, 8, 9, 10, 11, 12, 14, 16, 20, 24, 40] {
            let mut ask = permission();
            ask.detail = Some("An important change.\n".repeat(30));
            ask.until = Some(NOW + 86400);
            let mut pane = Pane::new(cols, rows, vec![ask]);
            let mut data = details();
            data.session.title =
                "Check the complete nightly report and its final recommendation".into();
            data.session.summary =
                "Compared the prior results and collected the remaining measurements.".into();
            pane.below.details(Some(data), pane.ms);
            pane.below.shown(pane.ms);
            pane.wait();
            for key in ["", F6, CTRL_Q, F6, ESC, ESC, F6] {
                assert!(pane.types(key).is_empty());
                let h = pane.below.height();
                assert!(h <= rows - 2, "{cols}x{rows} {key:?} {h}\n{}", pane.text());
                assert_eq!(usize::from(h), pane.below.print().len());
                if !pane.below.here() && cols >= 22 && rows >= 8 {
                    assert!(pane.below.has_details());
                }
            }
        }
    }
}

#[test]
fn expansion_and_summary_refresh_preserve_the_chosen_answer() {
    let mut pane = Pane::new(80, 24, vec![permission()]);
    let mut data = details();
    pane.below.details(Some(data.clone()), pane.ms);
    pane.below.shown(pane.ms);
    pane.types(CTRL_Q);
    pane.types(RIGHT);
    pane.types(F6);
    data.session.summary = "A new summary".into();
    pane.below.details(Some(data), pane.ms);
    pane.below.shown(pane.ms);
    pane.wait();
    let asks = pane.types("\r");
    assert!(
        matches!(&asks[..],[HomeRequest::Answer {given:Given::One(id),..}] if id=="1"),
        "{asks:?}\n{}",
        pane.text()
    );
}

#[test]
fn a_moving_summary_cannot_turn_a_click_into_an_answer() {
    let mut pane = Pane::new(80, 24, vec![]);
    pane.below.details(Some(details()), pane.ms);
    pane.below.shown(pane.ms);
    pane.wait();
    let start = pane.find("F6");
    pane.down(start, 0);
    pane.set(vec![permission()]);
    pane.wait();
    pane.up(pane.find("Allow once"), 0);
    assert!(!pane.below.here());
    assert!(pane.text().contains("Permission"));
}

// [sessions.live] The title gets room ahead of repeated metadata. A
// tall pane can show a second line, including wide glyphs. Treat control
// sequences in an agent's summary as ordinary untrusted words.
#[test]
fn summaries_wrap_and_cannot_send_terminal_commands() {
    let mut p = Pane::new(80, 32, vec![]);
    let mut data = details();
    data.session.title = "Review the overnight build and release schedule".into();
    data.session.summary = format!(
        "{} final note \x1b]52;c;AA==\x07\u{202e}safe",
        "測量 ".repeat(16)
    );
    p.below.details(Some(data.clone()), p.ms);
    p.below.shown(p.ms);
    let preview = p.text();
    assert!(preview.contains(&data.session.title), "{preview}");
    assert!(
        preview.contains("Working") && preview.contains("F6"),
        "{preview}"
    );
    assert!(preview.contains("final note"), "{preview}");
    assert_eq!(p.stands(), (false, 3));
    for key in [F6, ESC] {
        p.types(key);
        let ansi = p.below.print().join("\n");
        assert!(!ansi.contains("\x1b]52") && !ansi.contains('\u{202e}'));
    }
    let mut ask = permission();
    ask.until = Some(NOW + 86000);
    let mut p = Pane::new(40, 24, vec![ask]);
    p.types(CTRL_Q);
    let first = p.text().lines().next().unwrap().to_owned();
    assert!(
        first.contains("23 h") && first.contains("F6 expand"),
        "{first}"
    );
    p.types(F6);
    let first = p.text().lines().next().unwrap().to_owned();
    assert!(
        first.contains("23 h") && first.contains("F6 fold"),
        "{first}"
    );
}

fn permission() -> Need {
    let mut ask = need(
        "edit",
        "Apply this mission edit?\nSaved title \"Options…\"\nProposed title \"Compare every option\"",
        Reply::One {
            answers: answers(&["Allow once", "Reject"]),
        },
    );
    ask.kind = NeedKind::Permission;
    ask
}

// [queue.show-all] [queue.person-answers] A mission edit has no default.
// The marker on a wrapped row means focus, not permission to send.
#[test]
fn expanding_and_resizing_a_mission_edit_waits_for_an_explicit_choice() {
    for (from, to) in [(80, 26), (26, 80), (40, 22), (22, 40)] {
        let mut edit = permission();
        edit.unchecked = true;
        edit.until = Some(NOW + 86000);
        let mut pane = Pane::new(from, 32, vec![edit]);
        assert!(pane.types(&format!("{CTRL_Q}{F6}")).is_empty());
        pane.cols = to;
        pane.below.resize(to, 32, pane.ms);
        pane.below.shown(pane.ms);
        pane.wait();
        let frame = pane.text();
        let heading = frame.lines().next().unwrap();
        assert!(heading.contains("F6"), "{frame}");
        if to >= 40 {
            assert!(heading.contains("←→ choose"), "{frame}");
        }
        assert!(pane.types("\r").is_empty());
        assert!(pane.types(DOWN).is_empty());
        assert_eq!(pane.below.queue.on, None);
        assert!(pane.types("\x1b[A").is_empty());
        assert!(pane.types("\r").is_empty());
        assert_eq!(pane.below.queue.on, None);
        assert_eq!(
            pane.types(&format!("{RIGHT}{RIGHT}\r")),
            [answer("edit", Given::One("1".into()))],
            "{from} to {to}\n{}",
            pane.text()
        );
    }
}

// [queue.person-answers] [screen.guard] Rex may finish sizing a new
// pane after the person has already opened and expanded its question.
#[test]
fn a_short_expanded_question_keeps_the_choices_through_a_resize() {
    for (from, to) in [(80, 99), (120, 99), (99, 80), (99, 42)] {
        let mut pane = Pane::new(from, 24, vec![store()]);
        pane.below.take(Some("store"), pane.ms);
        pane.below.shown(pane.ms);
        assert!(pane.types(F6).is_empty());
        pane.cols = to;
        pane.below.resize(to, 60, pane.ms);
        pane.below.shown(pane.ms);
        assert!(
            pane.text().contains("▸   Redis"),
            "{from} to {to}\n{}",
            pane.text()
        );
        // The new layout gets its own reading interval.
        assert!(pane.types("\r").is_empty());
        assert_eq!(
            pane.types(&format!("{RIGHT}\r")),
            [answer("store", Given::One("1".into()))],
            "{from} to {to}\n{}",
            pane.text()
        );
    }
}

// [queue.show-all] [queue.person-answers]
#[test]
fn a_resize_keeps_reject_and_waits_for_the_choices_to_have_focus() {
    let mut ask = permission();
    ask.detail = Some((1..=10).map(|n| format!("Change {n}\n")).collect());
    for rows in [8, 32] {
        let mut pane = Pane::new(99, 60, vec![ask.clone()]);
        assert!(pane.types(&format!("{CTRL_Q}{F6}{RIGHT}")).is_empty());
        pane.cols = 80;
        pane.below.resize(80, rows, pane.ms);
        pane.below.shown(pane.ms);
        pane.wait();
        if rows == 8 {
            assert!(!pane.text().contains("Change 10"), "{}", pane.text());
            assert!(pane.types("\r").is_empty());
            assert!(pane.types("\x1b[F").is_empty());
            assert_eq!(
                pane.types(&format!("{DOWN}\r")),
                [answer("edit", Given::One("1".into()))]
            );
        } else {
            assert!(pane.text().contains("Change 10"), "{}", pane.text());
            assert_eq!(pane.types("\r"), [answer("edit", Given::One("1".into()))]);
        }
    }
}

// [queue.show-all]
#[test]
fn reading_a_single_line_uses_the_singular() {
    let mut pane = Pane::new(99, 60, vec![store()]);
    assert!(pane.types(&format!("{CTRL_Q}{F6}{DOWN}")).is_empty());
    let text = pane.text();
    assert!(
        text.contains("1 line") && !text.contains("1 lines"),
        "{text}"
    );
}

// [queue.person-answers] [queue.answer-once] [queue.show-all]
#[test]
fn a_selected_mission_edit_can_be_answered_above_the_first_page() {
    for cols in [40, 60, 80] {
        let mut edit = permission();
        edit.unchecked = true;
        edit.detail = Some((1..=112).map(|n| format!("Change {n}\n")).collect());
        let mut pane = Pane::new(cols, 24, vec![edit]);
        assert!(pane.types(&format!("{CTRL_Q}{F6}\x1b[A")).is_empty());
        assert!(pane.text().contains("Allow once"), "{}", pane.text());
        assert!(!pane.text().contains("Change 112"));
        assert!(pane.types("\r").is_empty());
        assert_eq!(
            pane.types(&format!("{RIGHT}\r")),
            [answer("edit", Given::One("0".into()))],
            "{cols} {}",
            pane.text()
        );
    }
}

#[test]
fn a_long_permission_uses_available_rows_and_can_be_read_by_mouse() {
    let mut ask = permission();
    ask.detail = Some((1..=62).map(|n| format!("Change {n}\n")).collect());
    let mut pane = Pane::new(80, 32, vec![ask]);
    assert!(pane.text().contains("Change 9"), "{}", pane.text());
    assert!(!pane.text().contains("Allow once"));
    assert!(pane.click("Expand").is_none());
    pane.wait();
    assert!(pane.text().contains("Allow once"), "{}", pane.text());
    assert!(pane.click("End").is_none());
    pane.wait();
    assert!(pane.text().contains("Change 62"), "{}", pane.text());
    assert!(pane.click("Top").is_none());
    pane.wait();
    for _ in 0..5 {
        if pane.text().contains("Change 62") {
            break;
        }
        assert!(pane.click("Next").is_none());
        pane.wait();
    }
    assert!(pane.text().contains("Change 62"), "{}", pane.text());
    assert!(
        matches!(pane.click("Reject"), Some(HomeRequest::Answer { given: Given::One(id), .. }) if id == "1")
    );
}

#[test]
fn a_short_permission_can_expand_without_choosing_an_answer() {
    for cols in [40, 60, 80, 120] {
        let mut pane = Pane::new(cols, 28, vec![permission()]);
        assert!(pane.types(CTRL_Q).is_empty());
        assert!(pane.text().contains("F6"), "{}", pane.text());
        assert!(pane.types(F6).is_empty());
        let text = flat(&pane.text());
        for word in [
            "Allow once",
            "Reject",
            "Saved title",
            "Compare every option",
        ] {
            assert!(text.contains(word), "{cols} {text}");
        }
        assert!(pane.types(ESC).is_empty());
        assert!(pane.below.here());
        assert!(pane.types(ESC).is_empty());
        assert!(!pane.below.here());
    }
}

#[test]
fn a_line_count_never_hides_the_key_to_read_a_request() {
    for cols in [22, 26, 30, 32, 36, 40, 60, 80] {
        let mut ask = permission();
        ask.detail = Some("Read this too.\n".repeat(61));
        let mut pane = Pane::new(cols, 24, vec![ask]);
        assert!(pane.text().contains("Ctrl+Q"), "{cols} {}", pane.text());
        // The queue's own heading must never continue under our rule.
        assert!(
            pane.text().lines().nth(1).unwrap().contains("Apply"),
            "{cols} {}",
            pane.text()
        );
        pane.types(CTRL_Q);
        for _ in 0..2 {
            let text = pane.text();
            assert!(text.lines().next().unwrap().contains("F6"), "{cols} {text}");
            assert!(pane.types(F6).is_empty());
        }
    }
}

// [queue.person-answers]
#[test]
fn page_down_reaches_the_end_even_in_the_smallest_split() {
    for cols in [20, 22, 32, 40, 60, 80] {
        for rows in [8, 9, 10, 12, 16] {
            let mut ask = permission();
            ask.detail = Some((1..=24).map(|i| format!("Row {i:02} 終\n")).collect());
            let mut pane = Pane::new(cols, rows, vec![ask]);
            assert!(pane.types(CTRL_Q).is_empty());
            assert!(pane.types(F6).is_empty());
            let mut seen = String::new();
            for _ in 0..48 {
                let text = pane.text();
                seen.push_str(&text);
                if text.contains("Row 24 終") {
                    break;
                }
                assert!(pane.types("\x1b[6~").is_empty());
            }
            for i in 1..=24 {
                assert!(
                    seen.contains(&format!("Row {i:02} 終")),
                    "{cols}x{rows} {i}\n{}",
                    pane.text()
                );
            }
        }
    }
}

// [queue.show-all] [queue.person-answers] [screen.widths]
#[test]
fn one_down_from_the_last_visible_page_reaches_the_choices() {
    for (cols, rows) in [(22, 17), (40, 15), (80, 21), (100, 25)] {
        let mut ask = permission();
        ask.text = "Review the proposal?".into();
        ask.detail = Some((1..=48).map(|n| format!("Step {n:02} done\n")).collect());
        let mut pane = Pane::new(cols, rows, vec![ask]);
        assert!(pane.types(CTRL_Q).is_empty());
        assert!(pane.types(F6).is_empty());
        for _ in 0..48 {
            if pane.text().contains("Step 48 done") {
                break;
            }
            assert!(pane.types("\x1b[6~").is_empty());
        }
        assert!(pane.text().contains("Step 48 done"), "{}", pane.text());
        assert!(pane.types(DOWN).is_empty());
        assert_eq!(
            pane.types(&format!("{RIGHT}\r")),
            [answer("edit", Given::One("1".into()))],
            "{cols}x{rows}\n{}",
            pane.text()
        );
    }
}

#[test]
fn the_last_line_fits_without_making_room_for_a_pager() {
    let mut ask = permission();
    ask.detail = Some((1..=15).map(|n| format!("Change {n}\n")).collect());
    let mut pane = Pane::new(100, 22, vec![ask]);
    pane.types(CTRL_Q);
    pane.types(F6);
    let text = pane.text();
    assert_eq!(pane.below.height(), 20, "{text}");
    assert!(text.contains("Change 15"), "{text}");
    assert!(!text.contains("Prev"), "{text}");
    assert_eq!(
        pane.types(&format!("{RIGHT}\r")),
        [answer("edit", Given::One("1".into()))]
    );
}

#[test]
fn an_expanded_permission_reaches_every_line_and_pins_the_decision() {
    for cols in [40, 60, 80, 120] {
        let mut ask = permission();
        ask.detail = Some((0..70).map(|i| format!("Line {i:02} done\n")).collect());
        let mut pane = Pane::new(cols, 22, vec![ask]);
        assert!(pane.types(CTRL_Q).is_empty());
        assert!(pane.types(F6).is_empty());
        let mut seen = String::new();
        for _ in 0..30 {
            let text = pane.text();
            assert!(text.contains("Allow once"), "{text}");
            assert!(text.contains("Reject"), "{text}");
            seen.push_str(&text);
            if text.contains("Line 69 done") {
                break;
            }
            assert!(pane.types(DOWN).is_empty());
        }
        for i in 0..70 {
            assert!(seen.contains(&format!("Line {i:02} done")), "{i} {seen}");
        }
        assert!(pane.types(ESC).is_empty());
    }
}
const RIGHT: &str = "\x1b[C";
const LEFT: &str = "\x1b[D";
const DOWN: &str = "\x1b[B";
const ESC: &str = "\x1b";

// [queue.first]
#[test]
fn the_whole_question_stands_below_its_session() {
    for (cols, rows) in [
        (360, 93),
        (315, 87),
        (156, 82),
        (104, 39),
        (99, 82),
        (82, 24),
        (40, 30),
    ] {
        let mut pane = Pane::new(cols, rows, vec![folders()]);
        for here in [false, true] {
            if here {
                pane.types(CTRL_Q);
            }
            assert_eq!(pane.below.here(), here);
            let text = pane.text();
            let line = text.lines().next().unwrap();
            assert_eq!(line.chars().count(), usize::from(cols), "{text}");
            assert!(line.contains("? Question"), "{text}");
            let hint = if here { "Esc back" } else { "Ctrl+Q answer" };
            assert!(line.contains(hint), "{text}");
            let words = flat(&text.replace('▸', " "));
            assert!(words.contains(&flat(folders().text.as_str())), "{text}");
            let choices = "· Remove builds older than 14 days · Delete the 32 GB test machine \
                           · Leave both alone Other… Send Later";
            assert!(words.ends_with(choices), "{text}");
            assert!(pane.below.height() <= rows / 2);
            assert!(!text.contains("Tidy the shared folder"), "{text}");
        }
    }
}

#[test]
fn a_low_terminal_keeps_its_rows() {
    let mut pane = Pane::new(82, LOWEST - 1, vec![folders()]);
    assert_eq!((pane.below.height(), pane.below.print().len()), (0, 0));
    pane.types(CTRL_Q);
    pane.below.take(Some("folders"), pane.ms);
    assert!(!pane.below.here());

    pane.below.resize(82, LOWEST, pane.ms);
    assert_eq!(pane.below.height(), LOWEST / 2);
    pane.types(CTRL_Q);
    assert_eq!(pane.below.height(), LOWEST - 2);
    // Nobody can go on in rows that are no more there.
    pane.below.resize(82, LOWEST - 1, pane.ms);
    assert!(!pane.below.here());
}

// [queue.person-answers]
#[test]
fn a_question_that_arrives_takes_no_key() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    assert_eq!(pane.types("y \r\x1b[B\r"), []);
    assert!(!pane.below.here());
    assert!(!pane.below.drops(Key::plain(Code::Enter), pane.ms));
    pane.types(CTRL_Q);
    assert_eq!(pane.types("\r"), [answer("store", Given::One("0".into()))]);
    // The client has the keys again, but not an Enter that is still down.
    assert!(!pane.below.here());
    pane.ms -= 1;
    assert!(pane.below.listens(pane.ms));
    assert!(!pane.below.drops(Key::plain(Code::Char('y')), pane.ms));
    assert!(pane.below.drops(Key::plain(Code::Enter), pane.ms));
    pane.wait();
    assert!(!pane.below.drops(Key::plain(Code::Enter), pane.ms));
}

#[test]
fn several_answers_go_together() {
    let mut pane = Pane::new(104, 39, vec![folders()]);
    pane.types(CTRL_Q);
    assert_eq!(pane.types("\r"), []);
    assert_eq!(pane.types(&format!("{RIGHT} ")), []);
    assert_eq!(pane.text().matches('✓').count(), 2, "{}", pane.text());
    let send = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    let both = Given::Several(vec!["0".into(), "1".into()]);
    assert_eq!(pane.types(&send), [answer("folders", both)]);
}

#[test]
fn an_answer_in_own_words_begins_with_its_first_letter() {
    let own = |words: &str| Given::Text(words.into());
    for (need, id) in [
        (folders(), "folders"),
        (store(), "store"),
        (text("Which name?"), "name"),
    ] {
        let mut pane = Pane::new(104, 39, vec![need]);
        pane.types(CTRL_Q);
        // An L is a letter like any other here, although it puts off a question in the queue.
        assert_eq!(pane.types("Leave it\r"), [answer(id, own("Leave it"))]);
        let mut pasted = Pane::new(104, 39, vec![pane.below.home.needs[0].clone()]);
        pasted.types(CTRL_Q);
        pasted.types("\x1b[200~all of\nthem\x1b[201~");
        assert_eq!(pasted.types("\r"), [answer(id, own("all of\nthem"))]);
    }
}

#[test]
fn a_question_without_own_words_says_so() {
    let reply = Reply::One {
        answers: answers(&["Yes", "No"]),
    };
    let mut pane = Pane::new(104, 39, vec![need("sure", "Go on?", reply)]);
    pane.types(CTRL_Q);
    let height = pane.below.height();
    for words in ["y", "\x1b[200~yes\x1b[201~"] {
        assert_eq!(pane.types(words), []);
        assert!(pane.text().contains(SET), "{}", pane.text());
        assert_eq!(pane.below.height(), height);
        pane.below.tick(pane.below.now + READ, pane.ms);
        assert!(!pane.text().contains(SET), "{}", pane.text());
    }
    assert_eq!(pane.types("l"), [later("sure")]);
}

// [queue.next]
#[test]
fn a_question_put_off_leaves_one_row() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    let height = pane.below.height();
    pane.types(CTRL_Q);
    let to_later = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    assert_eq!(pane.types(&to_later), [later("store")]);
    assert_eq!((pane.below.here(), pane.below.height()), (false, 1));
    let row = pane.text();
    assert!(
        row.contains("Which store should hold the counters?"),
        "{row}"
    );
    assert!(row.contains("Ctrl+Q answer"), "{row}");
    // It is all there for whoever comes back, and folds up again behind them.
    pane.types(CTRL_Q);
    assert_eq!((pane.below.here(), pane.below.height()), (true, height));
    pane.types(ESC);
    assert_eq!((pane.below.here(), pane.below.height()), (false, 1));
    // Another question is news, and so is another version of this one.
    pane.set(vec![store(), folders()]);
    assert!(pane.below.height() > 1);
    pane.set(vec![store()]);
    assert_eq!(pane.below.height(), 1);
    pane.set(vec![Need {
        seen: "2".into(),
        ..store()
    }]);
    assert_eq!(pane.below.height(), height);
}

// [queue.first] [screen.widths] The countdown changes while the
// question is folded. Neither the page number nor the time can hide it.
#[test]
fn a_folded_form_still_names_its_question() {
    for client in Client::ALL {
        let mut need = part(1);
        let header = crate::sample::set_question(&mut need, client, "Which one do you want?", None);
        need.until = Some(NOW + 3_600);
        for width in 40..=80 {
            let mut pane = Pane::new(width, 30, vec![need.clone()]);
            assert!(pane.types(CTRL_Q).is_empty());
            let to_later = format!("{RIGHT}{RIGHT}{RIGHT}\r");
            assert_eq!(pane.types(&to_later), [later("part-1")]);
            for (elapsed, time) in [(0, "1 h"), (1, "59 min"), (3_541, "59 s"), (3_591, "9 s")] {
                pane.below.tick(NOW + elapsed, pane.ms);
                assert_eq!(pane.stands(), (false, 1));
                let folded = pane.text();
                assert!(
                    folded.contains("Which one"),
                    "{client:?} at {width}: {folded}"
                );
                assert!(folded.contains("Ctrl+Q answer"), "{folded}");
                assert!(folded.contains(&format!(" {time} ")), "{folded}");
            }
            for key in [CTRL_Q, F6] {
                assert!(pane.types(key).is_empty());
                let full = pane.text();
                assert!(
                    full.contains("Which one") && header.is_none_or(|s| full.contains(s)),
                    "{full}"
                );
            }
        }
    }
}

// [queue.first] [screen.widths] A split can narrow after the question
// was put aside. Keep the way back beside the first words.
#[test]
fn a_narrow_split_keeps_the_key_to_reopen_the_question() {
    for (prompt, first) in [
        ("Which drink do you want?", "Whi"),
        ("お飲み物はいかがですか？", "お"),
    ] {
        let mut pane = Pane::new(
            80,
            30,
            vec![Need {
                client: Some(Client::OpenCode),
                text: format!("Drink · 1 of 2\n{prompt}"),
                ..part(1)
            }],
        );
        assert_eq!(pane.click("Later"), Some(later("part-1")));
        for cols in (20..40).rev() {
            pane.cols = cols;
            pane.below.resize(cols, 30, pane.ms);
            pane.below.shown(pane.ms);
            pane.wait();
            let row = pane.text();
            assert_eq!(pane.stands(), (false, 1));
            assert!(
                row.contains(first) && row.contains("Ctrl+Q"),
                "{cols} {row}"
            );
        }
        assert!(pane.types(CTRL_Q).is_empty());
        assert!(pane.below.here());
    }
}

// [queue.first] [queue.person-answers] Only the redundant Question label
// gives way to the prompt. A permission keeps its warning.
#[test]
fn a_folded_permission_keeps_its_warning() {
    for width in [40, 60, 80, 120] {
        let mut pane = Pane::new(
            width,
            30,
            vec![Need {
                care: true,
                until: Some(NOW + 150),
                ..permission()
            }],
        );
        assert!(pane.types(CTRL_Q).is_empty());
        assert_eq!(pane.types("l"), [later("edit")]);
        let row = pane.text();
        assert!(
            row.contains("High risk") || row.contains("High-risk permission"),
            "{row}"
        );
        assert!(row.contains("Ctrl+Q answer"), "{row}");
    }
}

// [queue.next]
#[test]
fn a_question_put_off_stays_in_its_row_when_the_other_one_is_answered() {
    let mut pane = Pane::new(104, 39, vec![long(), store()]);
    assert_eq!(pane.click("Later"), Some(later("long")));
    pane.types(CTRL_Q);
    assert_eq!(pane.types("\r"), [answer("store", Given::One("0".into()))]);
    assert_eq!(pane.stands(), (false, 1), "{}", pane.text());
    pane.set(vec![long()]);
    assert_eq!(pane.stands(), (false, 1), "{}", pane.text());
}

#[test]
fn a_daemon_that_puts_nothing_off_opens_it_again() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    let height = pane.below.height();
    pane.types(CTRL_Q);
    let asked = pane.types(&format!("{RIGHT}{RIGHT}{RIGHT}\r"));
    let refused = |say: &str| refused(Refusal::Failed, say);
    pane.below
        .reply(&asked[0], refused("Vapor can't be reached."), pane.ms);
    assert_eq!(pane.below.height(), height);
    let has = |pane: &Pane, words: &str| {
        let text = pane.text();
        let first = text.lines().next().unwrap();
        assert!(first.contains(words), "{text}");
    };
    has(&pane, "Vapor can't be reached.");

    pane.types(CTRL_Q);
    let asked = pane.types("\r");
    pane.below
        .reply(&asked[0], refused("The question has changed."), pane.ms);
    // Nobody may be looking when it comes. So the reason stays, and the keys beside it.
    pane.below.tick(NOW + 60, pane.ms);
    has(&pane, "The question has changed.");
    has(&pane, "Ctrl+Q answer");
    pane.types(CTRL_Q);
    has(&pane, "The question has changed.");
    has(&pane, "Esc back");
    pane.types(RIGHT);
    has(&pane, "? Question");
    assert!(!pane.text().contains("has changed"), "{}", pane.text());

    // Once the question is gone, its reason has a few seconds.
    let asked = pane.types("\r");
    pane.below
        .reply(&asked[0], refused("Someone else answered."), pane.ms);
    pane.set(Vec::new());
    assert_eq!(pane.below.height(), 1);
    has(&pane, "Someone else answered.");
    pane.below.tick(NOW + 60 + READ, pane.ms);
    assert_eq!(pane.below.height(), 0);
}

// [queue.answer-once]
#[test]
fn a_reason_stays_only_on_its_own_question() {
    let mut pane = Pane::new(104, 39, vec![store(), long()]);
    pane.types(CTRL_Q);
    let asked = pane.types("\r");
    let say = "Vapor didn't reply.";
    // Somebody is at the other question by now.
    assert!(pane.text().contains("Keep both"), "{}", pane.text());
    pane.hears(&asked[0], refused(Refusal::Failed, say));
    assert!(pane.text().contains(say), "{}", pane.text());
    pane.below.tick(NOW + READ, pane.ms);
    assert!(!pane.text().contains(say), "{}", pane.text());
    assert!(pane.text().contains("Keep both"), "{}", pane.text());
}

// [queue.person-answers]
#[test]
fn a_message_without_a_question_takes_no_keys() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    let asked = pane.click("Redis").unwrap();
    pane.set(Vec::new());
    pane.hears(&asked, refused(Refusal::Gone, "Already answered."));
    pane.wait();
    assert!(pane.text().contains("Already answered."), "{}", pane.text());
    assert_eq!(pane.types(CTRL_Q), []);
    assert_eq!(pane.stands(), (false, 1));
    assert_eq!(pane.click("Already"), None);
    assert_eq!(pane.stands(), (false, 1));
    assert!(!pane.below.drops(Key::plain(Code::Char('f')), pane.ms));
}

#[test]
fn a_reason_gives_way_to_the_keys_in_a_narrow_window() {
    for cols in [40, 60, 80, 104] {
        let mut pane = Pane::new(cols, 39, vec![store()]);
        pane.types(CTRL_Q);
        let asked = pane.types("\r");
        let say = "Vapor didn't reply. Your answer may be lost.".into();
        let why = Refusal::Failed;
        pane.below
            .reply(&asked[0], HomeReply::Refused { why, say }, pane.ms);
        let text = pane.text();
        let first = text.lines().next().unwrap();
        assert!(first.contains("Ctrl+Q answer"), "{text}");
        assert!(first.contains("Vapor didn't"), "{text}");
        assert_eq!(first.contains("may be lost."), cols >= 80, "{text}");
    }
}

// [queue.person-answers]
#[test]
fn nothing_is_chosen_where_an_answer_needs_care() {
    let care = Need {
        care: true,
        ..store()
    };
    let unchecked = Need {
        unchecked: true,
        ..store()
    };
    for need in [care, unchecked] {
        let mut pane = Pane::new(104, 39, vec![need]);
        pane.types(CTRL_Q);
        assert_eq!(pane.types("\r\r"), []);
        assert_eq!(pane.types(&format!("{RIGHT}\r")).len(), 1);
    }
}

// [screen.guard]
#[test]
fn enter_answers_only_what_stood_there() {
    // Somebody opened the question on another screen, and Enter is still down.
    let mut pane = Pane::new(104, 39, vec![folders(), store()]);
    pane.below.take(Some("store"), pane.ms);
    pane.below.shown(pane.ms);
    let enter = || Input::Key(Key::plain(Code::Enter));
    for _ in 0..20 {
        assert_eq!(pane.below.input(enter(), pane.ms), None);
        pane.ms += HOLD / 4;
    }
    pane.wait();
    let first = Some(answer("store", Given::One("0".into())));
    assert_eq!(pane.below.input(enter(), pane.ms), first);

    // Another question comes to the same place just before Enter.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    let next = Need {
        id: "next".into(),
        ..store()
    };
    pane.set(vec![next]);
    pane.ms += HOLD - 1;
    assert_eq!(pane.below.input(enter(), pane.ms), None);
    pane.wait();
    assert!(pane.below.input(enter(), pane.ms).is_some());

    // One that is gone already gives the keys to nothing else.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.below.take(Some("folders"), pane.ms);
    assert!(!pane.below.here());
}

#[test]
fn one_enter_answers_one_question() {
    let mut pane = Pane::new(
        104,
        39,
        vec![
            store(),
            Need {
                id: "next".into(),
                ..store()
            },
        ],
    );
    pane.types(CTRL_Q);
    let enter = || Input::Key(Key::plain(Code::Enter));
    assert!(pane.below.input(enter(), pane.ms).is_some());
    pane.below.shown(pane.ms);
    assert_eq!(pane.below.input(enter(), pane.ms + HOLD / 2), None);
    assert!(pane.below.here());
}

// [queue.person-answers]
#[test]
fn a_question_that_went_away_keeps_what_somebody_wrote() {
    // A client's own question goes when its time is up, also in the middle of a word.
    let own = native("own", "Which store?", &["Redis", "Other…"]);
    let next = Need {
        id: "next".into(),
        ..store()
    };
    for need in [store(), own] {
        for then in [Vec::new(), vec![next.clone()]] {
            let mut pane = Pane::new(104, 39, vec![need.clone()]);
            pane.types(CTRL_Q);
            pane.types("the led");
            pane.set(then.clone());
            assert_eq!(pane.types("ger\r"), []);
            assert!(pane.below.here());
            assert!(pane.text().contains("the ledger"), "{}", pane.text());
            pane.types(ESC);
            assert!(!pane.text().contains("the ledger"), "{}", pane.text());
            let (here, height) = pane.stands();
            assert_eq!((here, height > 0), (!then.is_empty(), !then.is_empty()));
        }
    }

    // Nothing was written yet, so nothing stays. A key on its way isn't for the client.
    for begun in ["", "a\x7f"] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        pane.types(CTRL_Q);
        pane.types(begun);
        pane.set(Vec::new());
        assert_eq!((pane.below.here(), pane.below.height()), (false, 0));
        assert!(pane.below.drops(Key::plain(Code::Char('x')), pane.ms));
        pane.wait();
        assert!(!pane.below.listens(pane.ms));
    }
}

// [queue.person-answers]
#[test]
fn words_that_outlive_their_question_take_every_key() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.types("use the");
    pane.set(Vec::new());
    pane.types(" old one, please");
    let words = "use the old one, please";
    assert!(pane.text().contains(words), "{}", pane.text());

    // An Escape on its way was for the question. The next one is for the words.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.types("use the old one");
    pane.set(Vec::new());
    pane.ms += 10;
    pane.types(ESC);
    assert!(pane.text().contains("use the old one"), "{}", pane.text());
    assert!(pane.below.here());
    pane.types(ESC);
    assert_eq!(pane.stands(), (false, 0));
}

// [queue.person-answers]
#[test]
fn a_begun_answer_stays_when_its_question_goes_behind_somebodys_back() {
    let mut pane = kept("my words");
    assert!(pane.text().contains("my words"), "{}", pane.text());
    assert!(pane.text().contains("Ctrl+Q open"), "{}", pane.text());
    assert!(!pane.below.here() && pane.below.busy());
    pane.types(CTRL_Q);
    pane.types("\x01\x01\x03");
    assert_eq!(pane.copied(), "my words");
    pane.types(ESC);
    assert_eq!(pane.stands(), (false, 0), "{}", pane.text());

    // Whoever chooses another answer has given the words up, once the daemon has that one.
    for (reply, stay) in [
        (HomeReply::Done, false),
        (refused(Refusal::Failed, "Vapor didn't reply."), true),
    ] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        pane.types(CTRL_Q);
        pane.types("my words");
        let asked = pane.click("Redis").unwrap();
        pane.set(Vec::new());
        pane.hears(&asked, reply);
        let text = pane.text();
        assert_eq!(text.contains("Vapor didn't reply."), stay, "{text}");
        assert_eq!(text.contains("my words"), stay, "{text}");
        assert_eq!(pane.stands().1 > 0, stay, "{text}");
    }

    // An empty field keeps nothing.
    let mut pane = wrote(104, "x");
    pane.types("\x7f");
    pane.types(CTRL_Q);
    pane.set(Vec::new());
    assert_eq!(pane.stands(), (false, 0), "{}", pane.text());
}

// [queue.first] [queue.person-answers]
#[test]
fn what_a_session_asks_comes_before_words_without_a_question() {
    let to_later = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    let first = answer("store", Given::One("0".into()));
    for (keys, sent, stays) in [("\r", first, 0), (&to_later, later("store"), 1)] {
        // It takes the place of the other question, or comes after that has gone.
        for later in [false, true] {
            let mut pane = if later {
                kept("my words")
            } else {
                let mut pane = wrote(104, "my words");
                pane.types(CTRL_Q);
                pane
            };
            pane.set(vec![store()]);
            let text = pane.text();
            assert!(text.contains("Which store"), "{text}");
            assert!(!text.contains("my words"), "{text}");
            assert_eq!(pane.below.needs().count(), 1);
            assert!(!pane.below.here() && pane.below.busy());
            pane.wait();
            pane.types(CTRL_Q);
            assert_eq!(pane.types(keys), std::slice::from_ref(&sent));
            // Then they have their turn, and the client has the keys.
            let text = pane.text();
            assert!(text.contains("my words"), "{text}");
            assert!(text.contains("Ctrl+Q open"), "{text}");
            assert!(!pane.below.here());
            assert_eq!(pane.below.needs().count(), 0);
            pane.types(CTRL_Q);
            pane.types(ESC);
            assert_eq!(pane.stands(), (false, stays), "{}", pane.text());
        }
    }

    // Whoever is at the words goes on there.
    let mut pane = wrote(104, "my words");
    pane.set(Vec::new());
    pane.set(vec![store()]);
    pane.types(" and more");
    assert!(pane.text().contains("my words and more"), "{}", pane.text());
    assert_eq!(pane.below.needs().count(), 0);
    pane.types(ESC);
    assert!(pane.text().contains("Which store"), "{}", pane.text());
    assert!(pane.below.here());

    // Whoever closes them stands at the question, which has as many rows as it needs.
    let next = Need {
        id: "next".into(),
        ..text("Which name?")
    };
    let mut pane = wrote(40, &"some words ".repeat(12));
    pane.set(Vec::new());
    pane.set(vec![next.clone()]);
    let before = pane.stands().1;
    pane.wait();
    pane.types(ESC);
    let mut alone = Pane::new(40, 40, vec![next]);
    alone.types(CTRL_Q);
    assert_eq!(pane.stands(), alone.stands());
    assert!(pane.stands().1 < before, "{}", pane.text());
    assert!(pane.writes(), "{}", pane.text());

    // So does somebody at another question. The words come after both.
    let mut pane = Pane::new(104, 39, vec![store(), long(), colour()]);
    pane.types(CTRL_Q);
    pane.types("my words");
    pane.types(ESC);
    for _ in 0..3 {
        if !pane.text().contains("Which folder") {
            pane.types(DOWN);
        }
    }
    for (id, words) in [("long", "Which folder"), ("colour", "Which colour")] {
        pane.set(match id {
            "long" => vec![long(), colour()],
            _ => vec![colour()],
        });
        pane.wait();
        assert!(pane.text().contains(words), "{}", pane.text());
        assert!(pane.below.here());
        assert_eq!(pane.types("\r"), [answer(id, Given::One("0".into()))]);
    }
    assert!(pane.text().contains("my words"), "{}", pane.text());
}

// [queue.first]
#[test]
fn whoever_opens_a_question_gets_it_before_words_without_one() {
    for here in [false, true] {
        let mut pane = kept("my words");
        if here {
            pane.types(CTRL_Q);
        }
        pane.set(vec![store(), long()]);
        pane.below.take(Some("long"), pane.ms);
        pane.below.shown(pane.ms);
        let text = pane.text();
        assert!(text.contains("Which folder"), "{text}");
        assert!(!text.contains("my words"), "{text}");
        assert!(pane.below.here());
        pane.wait();
        let sent = answer("long", Given::Text("neither".into()));
        assert_eq!(pane.types("neither\r"), [sent]);
        assert!(pane.below.queue.has_draft());
    }
}

// [screen.guard] [queue.person-answers]
#[test]
fn escape_closes_only_the_words_that_somebody_saw() {
    let escape = |pane: &mut Pane| {
        let key = Input::Key(Key::plain(Code::Esc));
        assert_eq!(pane.below.input(key, pane.ms), None);
    };
    for (clicks, later) in [(false, 0), (false, 30), (false, HOLD - 1), (true, 30)] {
        // Two of them are left without their questions.
        let mut pane = Pane::new(104, 39, vec![store(), long()]);
        pane.types(CTRL_Q);
        pane.types("other words");
        pane.types(ESC);
        pane.types(&DOWN.repeat(3));
        pane.types("some words");
        pane.types(CTRL_Q);
        pane.set(Vec::new());
        pane.wait();
        pane.types(CTRL_Q);
        assert!(pane.text().contains("some words"), "{}", pane.text());
        if clicks {
            pane.tap("close", HOLD);
        } else {
            escape(&mut pane);
        }
        if later > 0 {
            // Otherwise both came in one read.
            pane.below.shown(pane.ms);
        }
        pane.ms += later;
        escape(&mut pane);
        pane.below.shown(pane.ms);
        let text = pane.text();
        assert!(text.contains("other words"), "{clicks} {later}: {text}");
        assert!(pane.below.here());
        pane.types(ESC);
        assert!(pane.text().contains("other words"), "{}", pane.text());
        pane.types(ESC);
        assert_eq!(pane.stands(), (false, 0), "{}", pane.text());
    }
}

// [queue.next]
#[test]
fn a_question_behind_closed_words_is_ready_for_its_answer() {
    let turned = |needs: Vec<Need>| {
        let mut pane = Pane::new(104, 39, needs);
        pane.types(CTRL_Q);
        pane
    };
    for need in [text("What should it be called?"), long(), colour()] {
        let one = turned(vec![store(), need.clone()]);
        // Here, words for another question already wait behind this one.
        let mut two = turned(vec![folders(), store(), need.clone()]);
        two.types("other words");
        two.types(CTRL_Q);
        two.set(vec![store(), need.clone()]);
        two.types(CTRL_Q);
        for mut pane in [one, two] {
            pane.types("my words");
            pane.set(vec![need.clone()]);
            assert!(pane.text().contains("no longer"), "{}", pane.text());
            assert!(pane.text().contains("my words"), "{}", pane.text());
            pane.wait();
            pane.types(ESC);
            // It looks as for anybody who turns to it.
            let other = turned(vec![need.clone()]);
            assert_eq!(pane.below.print(), other.below.print(), "{}", pane.text());
        }
    }
}

// [screen.tap] [queue.person-answers]
#[test]
fn a_click_on_words_without_a_question_only_turns_somebody_to_them() {
    for on in ["Question", "no longer", "my words"] {
        let mut pane = kept("my words");
        assert_eq!(pane.click(on), None);
        assert!(pane.below.here(), "{on:?}");
        assert!(pane.text().contains("my words"), "{on:?}");
        // From there, the notice does what it says.
        pane.wait();
        assert_eq!(pane.click(on), None);
        assert_eq!(pane.below.here(), on == "my words", "{}", pane.text());
    }
}

/// Somebody has answered in their own words. The daemon takes its time, so the question is back
/// before its word.
fn back(answer: &str) -> (Pane, Vec<HomeRequest>) {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    let asked = pane.types(&format!("{answer}\r"));
    comes_back(&mut pane, "Which store");
    (pane, asked)
}

fn comes_back(pane: &mut Pane, question: &str) {
    assert!(!pane.text().contains(question), "{}", pane.text());
    pane.below.tick(NOW + HIDE, pane.ms);
    pane.below.shown(pane.ms);
    pane.wait();
    assert!(pane.text().contains(question), "{}", pane.text());
}

// [queue.person-answers] [queue.answer-once]
#[test]
fn words_written_after_an_answer_went_out_stay() {
    for (begun, more, left) in [
        ("", "ask Ann first", Some("ask Ann first")),
        (
            "use Redis",
            ", ask Ann first",
            Some("use Redis, ask Ann first"),
        ),
        // What went out as it stands is done, and nobody misses an empty field.
        ("use Redis", "x\x7f", None),
        ("a", "\x7f\x7f", None),
        ("", "a\x7f", None),
    ] {
        for before in [false, true] {
            let (mut pane, asked) = back(begun);
            pane.types(CTRL_Q);
            if !begun.is_empty() {
                assert!(pane.types("\r").is_empty());
                assert!(pane.writes());
            }
            pane.types(more);
            pane.types(CTRL_Q);
            if before {
                pane.set(Vec::new());
            }
            pane.hears(&asked[0], HomeReply::Done);
            pane.set(Vec::new());
            let text = pane.text();
            assert_eq!(pane.stands().1 > 0, left.is_some(), "{more:?}: {text}");
            if let Some(left) = left {
                assert!(text.contains(left), "{text}");
            }
        }
    }
}

// [queue.person-answers]
#[test]
fn a_refusal_leaves_somebody_where_they_write() {
    let (mut pane, asked) = back("use Redis");
    pane.types(CTRL_Q);
    assert!(pane.types("!").is_empty());
    pane.hears(&asked[0], refused(Refusal::Gone, "Already answered."));
    pane.wait();
    pane.types(&format!("{LEFT}?"));
    assert!(pane.text().contains("use Redis?!"), "{}", pane.text());
}

// [queue.person-answers] [queue.answer-once] A refusal from an earlier
// field must not change what Left and Enter do in the new one.
#[test]
fn a_parked_answer_cannot_take_the_cursor_from_the_new_field() {
    for (typed, expected) in [("new words", "new word!s"), ("x\x7f", "!")] {
        let (mut pane, asked) = back("use Redis");
        pane.set(Vec::new());
        pane.set(vec![store()]);
        pane.wait();
        pane.types(CTRL_Q);
        pane.types(typed);
        assert!(pane.writes());
        pane.hears(&asked[0], refused(Refusal::Failed, "First failed."));
        pane.wait();
        assert!(pane.writes(), "{}", pane.text());
        assert_eq!(
            pane.types(&format!("{LEFT}!\r")),
            [answer("store", Given::Text(expected.into()))]
        );
    }
}

// [queue.answer-once]
#[test]
fn each_reply_is_about_its_own_answer() {
    let cases = ["", ", ask Ann first"].map(|more| [(more, false), (more, true)]);
    for (more, own) in cases.into_iter().flatten() {
        for goes in 0..3 {
            let (mut pane, first) = back("use Redis");
            pane.types(CTRL_Q);
            // The second answer is another one, or what stands in the field.
            assert!(pane.types(&format!("{more}x\x7f")).is_empty());
            let given = if own {
                Given::Text(format!("use Redis{more}"))
            } else {
                pane.types(ESC);
                pane.types(&format!("{LEFT}{LEFT}"));
                Given::One("0".into())
            };
            let second = pane.types("\r");
            assert_eq!(second, [answer("store", given)]);
            let late = refused(Refusal::Gone, "Already answered.");
            for (nth, (to, reply)) in [(&first[0], HomeReply::Done), (&second[0], late)]
                .into_iter()
                .enumerate()
            {
                if goes == nth {
                    pane.set(Vec::new());
                }
                pane.hears(to, reply);
            }
            pane.set(Vec::new());
            // Words that the daemon hasn't taken stay until somebody closes them. Nothing else
            // does.
            let text = pane.text();
            let stay = !more.is_empty();
            assert_eq!(text.contains("ask Ann"), stay, "{own} {goes}: {text}");
            if stay {
                pane.types(CTRL_Q);
                pane.types(ESC);
            }
            assert!(!pane.below.busy(), "{more:?} {own} {goes}: {text}");
        }
    }
}

// [queue.answer-once]
#[test]
fn an_answer_waits_for_the_daemon_also_in_an_open_field() {
    let name = text("What should it be called?");
    let again = format!("{CTRL_Q}\r");
    // The field of a question that takes only words is always open.
    for (need, opens) in [(name.clone(), ""), (name, CTRL_Q), (store(), &again)] {
        for (taken, goes_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut pane = Pane::new(104, 39, vec![need.clone()]);
            pane.types(CTRL_Q);
            let asked = pane.types("ask Ann\r");
            assert_eq!(asked, [answer(&need.id, Given::Text("ask Ann".into()))]);
            comes_back(&mut pane, &need.text);
            assert_eq!(pane.types(opens), []);
            let reply = match taken {
                true => HomeReply::Done,
                false => refused(Refusal::Gone, "Already answered."),
            };
            if goes_first {
                pane.set(Vec::new());
                assert!(!pane.text().contains("ask Ann"), "{}", pane.text());
            }
            pane.hears(&asked[0], reply);
            pane.set(Vec::new());
            let text = pane.text();
            assert_eq!(text.contains("ask Ann"), !taken, "{goes_first}: {text}");
            assert_eq!(pane.below.busy(), !taken);
        }
    }
}

// [queue.answer-once] [queue.person-answers]
#[test]
fn words_wait_for_every_answer_that_is_on_its_way() {
    let lost = || {
        refused(
            Refusal::Failed,
            "Vapor didn't reply. Your answer may be lost.",
        )
    };
    let late = || refused(Refusal::Gone, "Already answered.");
    // Somebody answers, and once more because the daemon says nothing. If it takes only the
    // first answer, do any words stay?
    let cases = [
        ("ask Ann\r", "\r\r".to_owned(), false),
        ("ask Ann\r", "\r first\r".into(), true),
        ("ask Ann\r", format!("{LEFT}{LEFT}\r"), false),
        ("\r", "ask Ann\r".into(), true),
    ];
    for (first, second, stay) in cases {
        for (replies, back, stay) in [
            ([HomeReply::Done, late()], false, stay),
            ([lost(), HomeReply::Done], false, false),
            ([lost(), HomeReply::Done], true, false),
            ([lost(), lost()], false, true),
            ([lost(), lost()], true, true),
        ] {
            let mut pane = Pane::new(104, 39, vec![store()]);
            pane.types(CTRL_Q);
            let mut asked = pane.types(first);
            comes_back(&mut pane, "Which store");
            pane.types(CTRL_Q);
            asked.extend(pane.types(&second));
            assert_eq!(asked.len(), 2, "{first:?} {second:?}");
            pane.set(Vec::new());
            assert!(!pane.text().contains("ask Ann"), "{}", pane.text());
            for (nth, (to, reply)) in asked.iter().zip(replies).enumerate() {
                if back && nth == 1 {
                    pane.set(vec![store()]);
                }
                assert!(pane.below.busy());
                pane.hears(to, reply);
            }
            pane.set(Vec::new());
            let text = pane.text();
            let count = text.matches("ask Ann").count();
            assert_eq!(count, usize::from(stay), "{first:?} {second:?}: {text}");
            if stay {
                pane.types(CTRL_Q);
                pane.types(ESC);
            }
            assert!(!pane.below.busy(), "{first:?} {second:?}: {text}");
        }
    }
}

// [queue.answer-once] [queue.person-answers]
#[test]
fn words_sent_after_a_chosen_answer_stay_when_they_are_refused() {
    for gone in 0..=2 {
        let mut pane = Pane::new(104, 39, vec![store()]);
        pane.types(CTRL_Q);
        pane.types("ask Ann");
        pane.types(ESC);
        let chosen = pane.types(&format!("{LEFT}{LEFT}\r"));
        assert_eq!(chosen, [answer("store", Given::One("0".into()))]);
        comes_back(&mut pane, "Which store");
        pane.types(CTRL_Q);
        assert!(pane.types("\r").is_empty());
        assert!(pane.writes());
        let words = pane.types("\r");
        assert_eq!(words, [answer("store", Given::Text("ask Ann".into()))]);
        let late = refused(Refusal::Gone, "Already answered.");
        for (at, (to, reply)) in [(&chosen[0], HomeReply::Done), (&words[0], late)]
            .into_iter()
            .enumerate()
        {
            if at == gone {
                pane.set(Vec::new());
            }
            pane.hears(to, reply);
        }
        pane.set(Vec::new());
        assert_eq!(
            pane.text().matches("ask Ann").count(),
            1,
            "{gone}: {}",
            pane.text()
        );
    }
}

// [queue.answer-once] The opposite order also matters. An accepted
// button the person chose after the write-in supersedes those words.
#[test]
fn a_later_accepted_choice_settles_the_draft_at_any_withdrawal() {
    for gone in 0..=2 {
        let (mut pane, words) = back("ask Ann");
        pane.types(CTRL_Q);
        let chosen = pane.types(&format!("{LEFT}{LEFT}\r"));
        assert_eq!(chosen, [answer("store", Given::One("0".into()))]);
        let lost = refused(Refusal::Failed, "First failed.");
        for (at, (to, reply)) in [(&words[0], lost), (&chosen[0], HomeReply::Done)]
            .into_iter()
            .enumerate()
        {
            if at == gone {
                pane.set(Vec::new());
            }
            pane.hears(to, reply);
        }
        pane.set(Vec::new());
        assert!(!pane.text().contains("ask Ann"), "{gone}: {}", pane.text());
    }
}

// [queue.person-answers] [queue.answer-once]
#[test]
fn words_that_come_back_do_not_hide_behind_an_answer_on_its_way() {
    let (mut pane, _) = back("use Redis");
    // The daemon is away for a moment, and again while somebody writes another answer.
    let away = |pane: &mut Pane| {
        pane.set(Vec::new());
        pane.set(vec![store()]);
        pane.wait();
    };
    away(&mut pane);
    pane.types(CTRL_Q);
    pane.types("ask Ann");
    away(&mut pane);
    pane.types(&format!("{CTRL_Q}{CTRL_Q}"));
    assert_eq!(
        pane.types(&format!("{LEFT}{LEFT}\r")),
        [answer("store", Given::One("0".into()))],
        "{}",
        pane.text()
    );
    pane.types(CTRL_Q);
    assert!(pane.text().contains("ask Ann"), "{}", pane.text());
    // The question they were for is hidden until the daemon has the answer.
    pane.set(vec![store(), long()]);
    assert!(pane.text().contains("ask Ann"), "{}", pane.text());
}

// [queue.person-answers]
#[test]
fn a_question_that_comes_back_has_its_begun_words() {
    let name = text("What should it be called?");
    for (need, cols) in [(store(), 104), (long(), 60), (name, 104), (folders(), 40)] {
        let first = need.text.split(' ').next().unwrap();
        // The daemon was away for so long that nobody knew what is asked.
        let mut pane = Pane::new(cols, 39, vec![need.clone()]);
        pane.types(CTRL_Q);
        pane.types("my words");
        pane.types(CTRL_Q);
        pane.set(Vec::new());
        assert!(pane.text().contains("no longer"), "{}", pane.text());
        pane.wait();
        pane.set(vec![need.clone()]);
        let text = pane.text();
        assert!(!text.contains("no longer"), "{text}");
        assert!(text.contains(first) && text.contains("my words"), "{text}");
        assert!(!pane.below.here());

        // Whoever writes on in the meantime loses no letter.
        let mut pane = Pane::new(cols, 39, vec![need.clone()]);
        pane.types(CTRL_Q);
        pane.types("my");
        for needs in [Vec::new(), vec![need.clone()]] {
            pane.set(needs);
            for letter in " own".chars() {
                pane.ms += 10;
                let key = Input::Key(Key::plain(Code::Char(letter)));
                assert_eq!(pane.below.input(key, pane.ms), None);
                pane.below.shown(pane.ms);
            }
        }
        assert!(!pane.text().contains("no longer"), "{}", pane.text());
        pane.wait();
        let sent = answer(&need.id, Given::Text("my own own words".into()));
        assert_eq!(pane.types(" words\r"), [sent]);
    }

    // In a low window, the field of a long question comes after its text.
    let mut pane = Pane::new(40, 12, vec![folders()]);
    pane.types(CTRL_Q);
    assert!(pane.text().contains("Show all"), "{}", pane.text());
    pane.types("\r");
    pane.types(&DOWN.repeat(12));
    pane.types("neither");
    assert!(pane.text().contains("neither"), "{}", pane.text());
    pane.set(Vec::new());
    pane.set(vec![folders()]);
    pane.wait();
    pane.types(" of them");
    assert!(pane.text().contains("neither of them"), "{}", pane.text());

    // One that somebody has answered stands there again. The daemon may not have the answer.
    let mut pane = Pane::new(104, 39, vec![store()]);
    assert!(pane.click("Redis").is_some());
    pane.set(Vec::new());
    pane.set(vec![store()]);
    assert!(pane.text().contains("Which store"), "{}", pane.text());
}

// [queue.person-answers]
#[test]
fn ticks_stay_with_the_words_beside_them() {
    let begun = || {
        let mut pane = Pane::new(104, 39, vec![folders()]);
        pane.types(CTRL_Q);
        pane.types(" ");
        pane.types("and the logs");
        pane
    };
    // The daemon was away for so long that nobody knew what is asked. Whoever stays at their
    // words finds everything as it was, and so does whoever comes back later.
    for stays in [true, false] {
        let [as_it_was, after_the_gap] = [false, true].map(|gap| {
            let mut pane = begun();
            if !stays {
                pane.types(CTRL_Q);
            }
            if gap {
                pane.set(Vec::new());
                pane.wait();
                assert!(pane.text().contains("and the logs"), "{}", pane.text());
                pane.set(vec![folders()]);
                pane.wait();
            }
            if !stays {
                pane.types(CTRL_Q);
                for _ in 0..9 {
                    if pane.below.queue.on != Some(Choice::Send) {
                        pane.types(RIGHT);
                    }
                }
            }
            (pane.text(), pane.types("\r"))
        });
        assert_eq!(as_it_was.1.len(), 1, "{}", as_it_was.0);
        assert_eq!(as_it_was, after_the_gap);
    }

    // An answer that the daemon never got goes out once more as it was.
    let mut pane = begun();
    let sent = pane.types("\r");
    pane.set(Vec::new());
    pane.hears(&sent[0], refused(Refusal::Failed, "Vapor didn't reply."));
    pane.set(vec![folders()]);
    pane.wait();
    pane.types(CTRL_Q);
    for _ in 0..9 {
        if pane.below.queue.on != Some(Choice::Send) {
            pane.types(RIGHT);
        }
    }
    assert_eq!(pane.types("\r"), sent, "{}", pane.text());

    // Whoever closes the words has given the ticks up, too.
    let mut pane = begun();
    pane.set(Vec::new());
    pane.wait();
    pane.types(ESC);
    assert_eq!(pane.stands(), (false, 0), "{}", pane.text());
    assert!(!pane.below.busy());
    pane.set(vec![folders()]);
    pane.wait();
    pane.types(CTRL_Q);
    let words = Given::Text("only the logs".into());
    assert_eq!(pane.types("only the logs\r"), [answer("folders", words)]);

    // Without any words beside it, a tick goes with its question.
    let mut pane = Pane::new(104, 39, vec![folders()]);
    pane.types(CTRL_Q);
    pane.types(" ");
    pane.set(Vec::new());
    assert!(!pane.below.busy());
}

// [queue.show-all] [queue.person-answers]
#[test]
fn up_from_the_first_page_reaches_the_choices_below_a_session() {
    for cols in [40, 60, 80] {
        for open in ["\r", F6] {
            let mut question = store();
            question.text = "Which store?\n".repeat(60);
            let mut pane = Pane::new(cols, 24, vec![question]);
            assert_eq!(pane.types(CTRL_Q), []);
            assert_eq!(pane.types(open), []);
            assert!(pane.text().contains("Which store?"), "{}", pane.text());
            assert_eq!(pane.types("\x1b[A"), []);
            assert!(pane.text().contains("▸   Redis"), "{}", pane.text());
            assert_eq!(pane.types(DOWN), []);
            assert!(pane.text().contains("▸   Which store?"), "{}", pane.text());
        }
    }
}

// [queue.show-all] [screen.widths] [queue.person-answers]
#[test]
fn wrapped_choices_without_a_default_return_to_the_same_page_below_a_session() {
    let mut question = long();
    question.unchecked = true;
    question.text = "Check this edit.\n".repeat(59);
    let mut pane = Pane::new(40, 24, vec![question]);
    assert_eq!(pane.types(CTRL_Q), []);
    assert_eq!(pane.types("\r"), []);
    let start = pane.text();
    assert!(start.contains("▸   Check this edit."), "{start}");
    assert_eq!(pane.types("\x1b[A"), []);
    let choices = pane.text();
    assert!(choices.contains("▸   Other…    Later"), "{choices}");
    assert!(choices.contains("←→ choose"), "{choices}");
    assert_eq!(pane.types(DOWN), []);
    assert_eq!(pane.text(), start);
}

// [queue.first]
#[test]
fn a_low_window_leads_to_the_answers() {
    let mut pane = Pane::new(60, 9, vec![long()]);
    let shows = pane.text();
    assert!(shows.contains("Which folder may I remove?"), "{shows}");
    assert!(shows.contains("Show answers    Later"), "{shows}");
    assert_eq!(pane.click("Show answers"), None);
    assert!(pane.below.here());
    assert!(pane.text().contains("▸   Keep both"), "{}", pane.text());
    pane.wait();
    let sent = answer("long", Given::One("0".into()));
    assert_eq!(pane.types("\r"), [sent]);

    // The words of this one fill the rows, and the way to its field comes after them.
    let mut pane = Pane::new(60, 9, vec![text("What should\nit be\ncalled?")]);
    pane.points(
        Input::Wheel {
            by: 9,
            col: 9,
            row: 2,
        },
        0,
    );
    pane.wait();
    assert!(pane.text().contains("Answer    Later"), "{}", pane.text());
    assert_eq!(pane.click("Answer"), None);
    assert!(pane.writes(), "{}", pane.text());
    pane.wait();
    let sent = answer("name", Given::Text("moss".into()));
    assert_eq!(pane.types("moss\r"), [sent]);
}

// [screen.guard]
#[test]
fn enter_waits_for_answers_that_another_window_size_brings() {
    let mut pane = Pane::new(40, 9, vec![long()]);
    pane.types(CTRL_Q);
    assert!(pane.text().contains("Show answers"), "{}", pane.text());
    pane.below.resize(40, 39, pane.ms);
    pane.below.shown(pane.ms);
    assert!(pane.text().contains("▸   Keep both"), "{}", pane.text());
    let enter = || Input::Key(Key::plain(Code::Enter));
    pane.ms += HOLD - 1;
    assert_eq!(pane.below.input(enter(), pane.ms), None);
    pane.wait();
    let first = answer("long", Given::One("0".into()));
    assert_eq!(pane.below.input(enter(), pane.ms), Some(first));
}

// [queue.person-answers] A fast daemon restart can finish before the
// reading interval for a resized question. It must keep the draft.
#[test]
fn an_answer_survives_a_resize_and_a_new_copy_of_the_same_question() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.below.details(Some(details()), pane.ms);
    pane.types(CTRL_Q);
    pane.types("Use a table");
    pane.cols = 80;
    pane.below.resize(pane.cols, 24, pane.ms);
    pane.below.shown(pane.ms);
    pane.below.details(None, pane.ms);
    pane.set(vec![store()]);
    pane.below.details(Some(details()), pane.ms);
    assert!(pane.types("\r").is_empty());
    assert!(pane.text().contains("Use a table"), "{}", pane.text());
    assert_eq!(
        pane.types("\r"),
        [answer("store", Given::Text("Use a table".into()))]
    );
}

// [queue.person-answers]
#[test]
fn a_window_that_is_low_for_a_moment_keeps_the_words_from_the_client() {
    let mut pane = wrote(104, "my words");
    pane.below.resize(104, LOWEST - 1, pane.ms);
    pane.below.shown(pane.ms);
    assert_eq!(pane.stands(), (false, 0));
    let letter = Key::plain(Code::Char('x'));
    for _ in 0..3 {
        assert!(pane.below.listens(pane.ms));
        assert!(pane.below.drops(letter, pane.ms));
        pane.ms += HOLD - 1;
    }
    pane.wait();
    assert!(!pane.below.drops(letter, pane.ms));
    pane.below.resize(104, 39, pane.ms);
    pane.below.shown(pane.ms);
    assert!(pane.text().contains("my words"), "{}", pane.text());
    // Whoever wrote nothing down here has only the client.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.below.resize(104, LOWEST - 1, pane.ms);
    assert!(!pane.below.drops(letter, pane.ms));
}

// [queue.person-answers]
#[test]
fn what_somebody_writes_on_is_for_nobody_else() {
    let letter = |letter| Key::plain(Code::Char(letter));
    let enter = Key::plain(Code::Enter);
    // The question went away just before the first letter.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.set(Vec::new());
    for key in "neither, thanks".chars().map(letter).chain([enter]) {
        pane.ms += HOLD - 1;
        assert!(pane.below.listens(pane.ms));
        assert!(pane.below.drops(key, pane.ms), "{key:?}");
    }
    // An arrow says nothing about whether somebody writes on.
    pane.ms += HOLD - 1;
    assert!(pane.below.drops(Key::plain(Code::Up), pane.ms));
    pane.ms += 1;
    assert!(!pane.below.listens(pane.ms));
    assert!(!pane.below.drops(enter, pane.ms));

    // Another question takes its place. The words don't begin an answer to that one, and the
    // Enter after them sends none.
    let next = Need {
        id: "next".into(),
        ..store()
    };
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.set(vec![next.clone()]);
    for key in "neither".chars().map(letter).chain([enter]) {
        pane.ms += HOLD - 1;
        assert_eq!(pane.below.input(Input::Key(key), pane.ms), None, "{key:?}");
        pane.below.shown(pane.ms);
    }
    assert!(!pane.text().contains("neither"), "{}", pane.text());
    pane.wait();
    assert_eq!(pane.types("\r"), [answer("next", Given::One("0".into()))]);

    // A paste is no different.
    let paste = || Input::Paste("neither\nof them".into());
    for then in [Vec::new(), vec![next]] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        pane.types(CTRL_Q);
        pane.set(then.clone());
        pane.ms += HOLD - 1;
        assert_eq!(pane.below.drops_paste(pane.ms), then.is_empty());
        assert_eq!(pane.below.input(paste(), pane.ms), None);
        assert!(!pane.text().contains("neither"), "{}", pane.text());
        pane.ms += HOLD - 1;
        assert_eq!(pane.below.input(paste(), pane.ms), None);
        assert!(!pane.text().contains("neither"), "{}", pane.text());
        pane.wait();
        assert!(!pane.below.drops_paste(pane.ms));
        pane.below.input(paste(), pane.ms);
        assert_eq!(pane.text().contains("neither"), !then.is_empty());
    }
}

// [screen.guard] [queue.person-answers]
#[test]
fn whoever_closes_words_and_types_on_answers_no_other_question() {
    let hits = |pane: &mut Pane, code: Code, later: u64| {
        pane.ms += later;
        let asked = pane.below.input(Input::Key(Key::plain(code)), pane.ms);
        pane.below.shown(pane.ms);
        asked
    };
    // Behind the words of a question that is gone, the session asks something else.
    let closes = |next: &Need, clicks: bool| {
        let mut pane = wrote(104, "my words");
        pane.set(Vec::new());
        pane.wait();
        pane.set(vec![next.clone()]);
        pane.wait();
        if clicks {
            pane.tap("Esc close", 0);
        } else {
            assert_eq!(hits(&mut pane, Code::Esc, 0), None);
        }
        assert!(!pane.text().contains("my words"), "{}", pane.text());
        assert!(pane.below.here());
        pane
    };
    let chosen = Need {
        id: "next".into(),
        ..store()
    };
    for next in [chosen, need("next", "Which name?", Reply::Text)] {
        for clicks in [false, true] {
            for (words, pace) in [
                ("ls\r", 30),
                ("ls -la\r", 100),
                ("now fix the tests\r", HOLD - 1),
            ] {
                let mut pane = closes(&next, clicks);
                let shows = pane.text();
                for letter in words.chars() {
                    let code = match letter {
                        '\r' => Code::Enter,
                        letter => Code::Char(letter),
                    };
                    assert_eq!(hits(&mut pane, code, pace), None, "{words:?} {pace}");
                }
                assert_eq!(pane.text(), shows);
                // After a pause, the keys are for the question.
                pane.wait();
                let moss = answer("next", Given::Text("moss".into()));
                assert_eq!(pane.types("moss\r"), [moss]);
            }
            // Whoever leaves that question, too, is with the client at once.
            let mut pane = closes(&next, clicks);
            assert_eq!(hits(&mut pane, Code::Esc, 60), None);
            assert!(!pane.below.here());
            for code in [Code::Char('l'), Code::Enter] {
                assert!(!pane.below.drops(Key::plain(code), pane.ms + 60));
            }
            assert!(!pane.below.drops_paste(pane.ms + 60));
            // If it goes by itself, they had no part in that.
            let mut pane = closes(&next, clicks);
            pane.ms += 60;
            pane.set(Vec::new());
            assert_eq!(pane.stands(), (false, 0));
            for code in [Code::Char('l'), Code::Enter] {
                assert!(pane.below.drops(Key::plain(code), pane.ms + 60));
            }
        }
    }

    // Behind the last words, there is only the client.
    let mut pane = kept("my words");
    pane.types(CTRL_Q);
    assert_eq!(hits(&mut pane, Code::Esc, 0), None);
    assert_eq!(pane.stands(), (false, 0));
    assert!(!pane.below.drops(Key::plain(Code::Char('l')), pane.ms + 60));

    // When a question goes by itself, an Enter on its way was for that one, also after an Escape.
    let mut pane = Pane::new(104, 39, vec![long()]);
    pane.types(CTRL_Q);
    pane.set(vec![store()]);
    assert_eq!(hits(&mut pane, Code::Esc, 100), None);
    assert!(!pane.below.here());
    assert!(pane.below.drops(Key::plain(Code::Enter), pane.ms + 100));
}

// [queue.next]
/// Whoever has turned the wheel over a question sees the next one from its first line.
#[test]
fn another_question_begins_at_its_first_line() {
    let asks = |id: &str| {
        let lines: Vec<_> = (1..=4).map(|nth| format!("{id} {nth}")).collect();
        need(id, &lines.join("\n"), long().reply)
    };
    // The heading counts the questions, so compare the rows below it.
    let rows = |pane: &Pane| pane.text().split_once('\n').unwrap().1.to_owned();
    let mut wrong = Vec::new();
    // A focused card gets more rows. At 20 columns "Show all (4 lines)" wraps, so it scrolls.
    for (here, cols, height) in [(false, 60, 9), (true, 20, 8)] {
        let (first, other) = (asks("Folder"), asks("Shelf"));
        let again = Need {
            seen: "2".into(),
            text: other.text.clone(),
            ..first.clone()
        };
        let card = |need: &Need| {
            let mut pane = Pane::new(cols, height, vec![need.clone()]);
            if here {
                assert_eq!(pane.types(CTRL_Q), []);
            }
            pane
        };
        for next in [&other, &again] {
            let mut pane = card(&first);
            let begins = rows(&pane);
            assert!(begins.trim_start().starts_with("Folder 1"), "{begins}");
            let (by, col, row) = (9, 9, 2);
            pane.points(Input::Wheel { by, col, row }, 100);
            let turned = rows(&pane);
            assert!(turned.trim_start().starts_with("Folder 2"), "{turned}");
            // One that waits behind it moves nothing.
            pane.set(vec![first.clone(), other.clone()]);
            assert_eq!(rows(&pane), turned);
            pane.set(vec![next.clone()]);
            let (has, wants) = (pane.text(), card(next).text());
            assert!(wants.contains("Shelf 1"), "{wants}");
            if has != wants {
                wrong.push(format!("{here} {}\n{has}\n{wants}", next.id));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

// [queue.first] In the client's own pane the session is already
// visible. Removing its badge must not lose how to read the next field.
#[test]
fn the_next_field_has_a_question_below_its_client() {
    for width in [40, 60, 80, 120] {
        let next = Need {
            client: Some(Client::OpenCode),
            text: "Drink · 1 of 2\nWhich one do you want?".into(),
            ..part(1)
        };
        let pane = Pane::new(width, 36, vec![store(), next]);
        let screen = pane.text();
        assert!(
            screen.contains("Which one") || screen.contains("Which o…"),
            "{width} {screen}"
        );
        assert!(
            !screen.contains("Drink")
                && !screen.contains("Opn")
                && !screen.contains("Tidy the shared"),
            "{screen}"
        );
    }
}

// [queue.person-answers] A field label can look exactly like a page
// number. The broker knows whether a review follows.
#[test]
fn only_a_staged_opencode_field_keeps_the_keys() {
    for (heading, more) in [
        ("Drink · 1 of 2", true),
        ("Cup · 2 of 2", true),
        ("Question 1 of 2", false),
        ("Drink · 1 of 2", false),
    ] {
        let field = Need {
            client: Some(Client::OpenCode),
            seen: vapor_proto::below::native_version(1, more),
            text: format!("{heading}\nWhich one do you want?"),
            ..part(1)
        };
        let mut pane = Pane::new(80, 30, vec![field.clone()]);
        assert!(pane.types(CTRL_Q).is_empty());
        assert_eq!(
            pane.types("\r"),
            [answer_to(&field, Given::One("0".into()))]
        );
        pane.set(Vec::new());
        assert_eq!(pane.below.here(), more, "{heading}");
        if more {
            assert!(pane.types("x\r").is_empty());
            let review = Need {
                client: Some(Client::OpenCode),
                ..native(
                    "send",
                    "Send these answers together?\n\nDrink\nTea",
                    &["Send answers"],
                )
            };
            pane.set(vec![review.clone()]);
            assert!(pane.below.here());
            pane.wait();
            assert_eq!(
                pane.types("\r"),
                [answer_to(&review, Given::One("0".into()))]
            );
            assert_eq!(pane.stands(), (false, 0));
        }
    }
}

/// Somebody has answered the first question of a form with two.
fn answers_the_first(needs: Vec<Need>) -> Pane {
    let mut pane = Pane::new(104, 39, needs);
    pane.types(CTRL_Q);
    let first = answer_to(&part(1), Given::One("0".into()));
    assert_eq!(pane.types("\r"), [first]);
    pane
}

// [queue.person-answers]
#[test]
fn a_form_keeps_the_keys_between_its_questions() {
    let mut pane = answers_the_first(vec![part(1)]);
    let (here, height) = pane.stands();
    assert!(here);
    // For a moment the daemon has the first one still, and then none.
    for needs in [vec![part(1)], Vec::new()] {
        pane.set(needs);
        assert_eq!(pane.types(&format!("{RIGHT}x\r \x1b[200~two\x1b[201~")), []);
        assert_eq!(pane.stands(), (true, height));
        let text = pane.text();
        assert!(text.starts_with("━━ ? Question ━━"), "{text}");
        assert_eq!(text.trim_end().lines().count(), 1, "{text}");
    }
    pane.set(vec![part(2)]);
    assert_eq!(pane.stands(), (true, height));
    let second = answer_to(&part(2), Given::One("1".into()));
    assert_eq!(pane.types(&format!("{RIGHT}\r")), [second]);
    pane.set(Vec::new());

    // Nothing follows the request to send them all.
    let send = native("send", "Send these answers together?", &["Send answers"]);
    pane.set(vec![send.clone()]);
    assert!(pane.below.here());
    pane.wait();
    let sent = answer_to(&send, Given::One("0".into()));
    assert_eq!(pane.types("\r"), [sent]);
    assert_eq!(pane.stands(), (false, 0));
}

#[test]
fn a_form_that_goes_no_further_gives_the_keys_back() {
    let letter = Key::plain(Code::Char('x'));
    // The next question doesn't come.
    let mut pane = answers_the_first(vec![part(1)]);
    let (_, height) = pane.stands();
    pane.set(Vec::new());
    pane.below.tick(NOW + NEXT - 1, pane.ms);
    assert_eq!(pane.stands(), (true, height));
    pane.below.tick(NOW + NEXT, pane.ms);
    assert_eq!(pane.stands(), (false, 0));
    assert!(pane.below.drops(letter, pane.ms));
    pane.wait();
    assert!(!pane.below.listens(pane.ms));

    // Somebody doesn't wait for it. The rows stay for it, and it takes no key when it comes.
    for out in [ESC, CTRL_Q, "\x03"] {
        let mut pane = answers_the_first(vec![part(1)]);
        assert_eq!(pane.types(out), []);
        assert_eq!(pane.stands(), (false, height), "{out:?}");
        assert!(!pane.below.drops(letter, pane.ms));
        pane.set(vec![part(2)]);
        assert_eq!(pane.stands(), (false, height), "{out:?}");
        assert!(!pane.below.drops(letter, pane.ms));
    }

    // Another one that stands there was put off, and stays so.
    let mut pane = Pane::new(104, 39, vec![store(), part(1)]);
    pane.types(CTRL_Q);
    let to_later = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    assert_eq!(pane.types(&to_later), [later("store")]);
    assert_eq!(pane.types("\r").len(), 1);
    pane.set(vec![store()]);
    let text = pane.text();
    assert!(!text.contains("Which store"), "{text}");
    pane.below.tick(NOW + NEXT, pane.ms);
    assert_eq!(pane.stands(), (false, 1));
    assert!(pane.text().contains("Which store"), "{}", pane.text());
}

// [queue.person-answers] The client sends replies in order, but the
// person may already be waiting for a field of a different form.
#[test]
fn an_older_refusal_below_a_session_keeps_the_next_field_focused() {
    for reuse_id in [false, true] {
        for gap in [false, true] {
            let mut old = store();
            let first = part(1);
            if reuse_id {
                old.id.clone_from(&first.id);
            }
            let mut pane = Pane::new(61, 30, vec![old.clone()]);
            pane.types(CTRL_Q);
            let before = answer_to(&old, Given::One("0".into()));
            assert_eq!(pane.types("\r"), std::slice::from_ref(&before));
            pane.set(vec![first.clone()]);
            pane.wait();
            pane.types(CTRL_Q);
            let sent = answer_to(&first, Given::One("0".into()));
            assert_eq!(pane.types("\r"), std::slice::from_ref(&sent));
            if gap {
                pane.set(Vec::new());
            }
            let waiting = pane.stands();
            assert!(waiting.0);
            pane.hears(&before, refused(Refusal::Gone, "Already answered."));
            assert_eq!(pane.stands(), waiting, "gap {gap}, reused {reuse_id}");
            pane.hears(&sent, HomeReply::Done);
            pane.set(vec![part(2)]);
            assert!(pane.below.here());
            pane.wait();
            let next = answer_to(&part(2), Given::One("1".into()));
            assert_eq!(pane.types(&format!("{RIGHT}\r")), [next]);
        }
    }
}

// [queue.changed] A gap can remove all the rows for an answer before
// its reply arrives. An identical retry still owns the next field.
#[test]
fn a_retry_after_a_gap_keeps_its_own_reply_below_the_session() {
    for accepted in [false, true] {
        let mut pane = answers_the_first(vec![part(1)]);
        pane.set(Vec::new());
        pane.set(vec![part(1)]);
        pane.wait();
        let request = answer_to(&part(1), Given::One("0".into()));
        assert_eq!(pane.types("\r"), std::slice::from_ref(&request));
        let failed = || refused(Refusal::Failed, "Could not send.");
        pane.hears(&request, if accepted { HomeReply::Done } else { failed() });
        assert!(pane.below.next.is_some());
        pane.wait();
        assert_eq!(pane.types("\r"), []);
        pane.hears(&request, failed());
        assert!(pane.below.next.is_none());
        assert!(pane.below.here());
        pane.wait();
        assert_eq!(
            pane.types(&format!("{RIGHT}\r")),
            [answer_to(&part(1), Given::One("1".into()))]
        );
    }
}

// [queue.changed] Two requests to put off a question look identical on
// the wire even if the person saw different versions.
#[test]
fn a_retry_of_later_stays_folded_after_an_older_refusal() {
    let off = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    for new_version in [false, true] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        pane.types(CTRL_Q);
        assert_eq!(pane.types(&off), [later("store")]);
        let mut again = store();
        if new_version {
            again.seen = "2".into();
        } else {
            pane.set(Vec::new());
        }
        pane.set(vec![again]);
        pane.wait();
        pane.types(CTRL_Q);
        assert_eq!(pane.types(&off), [later("store")]);
        let folded = (false, 1);
        assert_eq!(pane.stands(), folded);
        pane.hears(
            &later("store"),
            refused(Refusal::Failed, "Could not defer."),
        );
        assert_eq!(pane.stands(), folded);
        pane.hears(&later("store"), HomeReply::Done);
        assert_eq!(pane.stands(), folded);
    }
}

// [queue.changed] A new question with the same ID can already be folded.
#[test]
fn an_older_refusal_does_not_reopen_a_later_version_below_the_session() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    let before = answer("store", Given::One("0".into()));
    assert_eq!(pane.types("\r"), std::slice::from_ref(&before));
    let newer = Need {
        seen: "2".into(),
        ..store()
    };
    pane.set(vec![newer]);
    pane.wait();
    pane.types(CTRL_Q);
    let off = format!("{RIGHT}{RIGHT}{RIGHT}\r");
    assert_eq!(pane.types(&off), [later("store")]);
    assert_eq!(pane.stands(), (false, 1));
    pane.hears(&before, refused(Refusal::Changed, "Already answered."));
    assert_eq!(pane.stands(), (false, 1));
}

#[test]
fn a_form_whose_answer_was_refused_asks_again() {
    let mut pane = answers_the_first(vec![part(1)]);
    let (_, height) = pane.stands();
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "Vapor can't be reached.".into(),
    };
    let request = answer_to(&part(1), Given::One("0".into()));
    pane.below.reply(&request, refused, pane.ms);
    pane.below.shown(pane.ms);
    assert_eq!(pane.stands(), (true, height));
    let text = pane.text();
    assert!(text.contains("Vapor can't be reached."), "{text}");
    assert!(text.contains("Which one do you want?"), "{text}");
    // An Enter that was meant for the next question doesn't send this one again.
    let enter = || Input::Key(Key::plain(Code::Enter));
    pane.ms += HOLD - 1;
    assert_eq!(pane.below.input(enter(), pane.ms), None);
    pane.wait();
    assert_eq!(pane.below.input(enter(), pane.ms), Some(request));
}

#[test]
fn a_click_in_a_form_leaves_the_keys_with_the_client() {
    let mut pane = Pane::new(104, 39, vec![part(1)]);
    let (_, height) = pane.stands();
    let first = answer_to(&part(1), Given::One("1".into()));
    assert_eq!(pane.click("Coffee"), Some(first));
    let letter = Key::plain(Code::Char('x'));
    for needs in [Vec::new(), vec![part(2)]] {
        pane.set(needs);
        // The rows don't move between two clicks.
        assert_eq!(pane.stands(), (false, height));
        assert!(!pane.below.drops(letter, pane.ms));
    }
    pane.wait();
    let second = answer_to(&part(2), Given::One("0".into()));
    assert_eq!(pane.click("Tea"), Some(second));
}

// [queue.person-answers]
#[test]
fn the_reader_works_before_and_during_a_written_answer() {
    for cols in [40, 60, 100] {
        let mut pane = Pane::new(cols, 26, vec![text("Which build?")]);
        assert!(pane.types(CTRL_Q).is_empty());
        for words in ["", "The latest"] {
            assert!(pane.types(words).is_empty());
            assert!(pane.text().contains("F6"), "{}", pane.text());
            assert!(pane.types(F6).is_empty());
            assert!(pane.below.queue.page.is_some(), "{}", pane.text());
            assert!(pane.text().contains(words), "{}", pane.text());
            assert!(pane.types(ESC).is_empty());
            assert!(pane.below.queue.page.is_none() && pane.below.here());
        }
        assert_eq!(
            pane.types(" build\r"),
            [answer("name", Given::Text("The latest build".into()))]
        );
    }
    let mut ask = text("Which build?");
    ask.detail = Some((1..=70).map(|n| format!("Build {n}\n")).collect());
    let mut pane = Pane::new(80, 22, vec![ask]);
    pane.types(CTRL_Q);
    assert!(pane.types(F6).is_empty());
    assert!(pane.text().contains("Esc"), "{}", pane.text());
    for _ in 0..12 {
        pane.types("\x1b[6~");
        if pane.text().contains("Build 70") {
            break;
        }
    }
    assert!(pane.text().contains("Build 70"), "{}", pane.text());
    assert!(pane.types(ESC).is_empty());
    assert!(pane.below.queue.page.is_none() && pane.below.here());
}

// [queue.person-answers] Returning to Other cannot choose the first
// suggestion or change a tick, even before the person types again.
#[test]
fn enter_after_ctrl_q_reopens_other_without_answering() {
    for client in Client::ALL {
        for width in [40, 60, 80] {
            for several in [false, true] {
                let mut item = native("store", "Which store?", &["Redis", "Postgres", "Other…"]);
                item.client = Some(client);
                item.seen = crate::sample::question_version(client, 1);
                if several {
                    item.reply = Reply::Several {
                        answers: answers(&["Redis", "Postgres", "Other…"]),
                    };
                }
                let mut pane = Pane::new(width, 39, vec![item.clone()]);
                pane.types(CTRL_Q);
                assert!(pane.types("the ledger").is_empty());
                pane.types(CTRL_Q);
                assert!(!pane.below.here());
                pane.types(CTRL_Q);
                pane.wait();
                assert!(!pane.writes());
                assert!(pane.types("\r").is_empty(), "{client:?} {width}");
                assert!(pane.writes(), "{}", pane.text());
                assert_eq!(
                    pane.types("\r"),
                    [answer_to(&item, Given::Text("the ledger".into()))]
                );
            }
        }
    }
}

#[test]
fn a_draft_waits_while_the_client_has_the_keys() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.types("the led");
    pane.types(CTRL_Q);
    assert!(!pane.below.here());
    assert_eq!(pane.types("nothing of this"), []);
    pane.types(CTRL_Q);
    assert_eq!(
        pane.types("ger\r"),
        [answer("store", Given::Text("the ledger".into()))]
    );
}

#[test]
fn a_begun_answer_is_work_that_another_program_would_lose() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    assert!(!pane.below.busy());
    pane.types(CTRL_Q);
    assert!(pane.below.busy());
    pane.types(CTRL_Q);
    assert!(!pane.below.busy());
    // Words, a tick, and an answer that the daemon hasn't confirmed.
    for (need, begun) in [(store(), "a"), (folders(), " "), (store(), "\r")] {
        let mut pane = Pane::new(104, 39, vec![need]);
        pane.types(CTRL_Q);
        pane.wait();
        pane.types(begun);
        pane.below.leave();
        assert!(!pane.below.here() && pane.below.busy(), "{begun:?}");
    }
}

#[test]
fn a_click_is_a_whole_answer() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    let sent = answer("store", Given::One("1".into()));
    assert_eq!(pane.click("Postgres"), Some(sent));
    assert!(!pane.below.here());

    // The rows came under a finger on its way down.
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.set(vec![Need {
        id: "next".into(),
        ..store()
    }]);
    pane.ms += HOLD - 1;
    assert_eq!(pane.click("Postgres"), None);
    // The line itself brings somebody to the question.
    pane.wait();
    assert_eq!(pane.click("Question"), None);
    assert!(pane.below.here());
}

// [screen.guard]
#[test]
fn a_row_that_has_just_moved_on_the_terminal_takes_no_click() {
    let mut moved = 0;
    for (cols, rows) in [(156, 82), (104, 39), (80, 24), (60, 40)] {
        for (first, label) in [(store(), "Postgres"), (long(), "Delete the archive")] {
            let one = vec![first.clone()];
            let two = vec![first, folders()];
            for (was, is) in [(&one, &two), (&two, &one)] {
                // The client has the rows above, so these end where the terminal ends.
                let mut pane = Pane::new(cols, rows, was.clone());
                let height = pane.stands().1;
                pane.set(is.clone());
                let now = pane.stands().1;
                if now == height {
                    continue;
                }
                moved += 1;
                for (row, col) in (0..now).flat_map(|row| [(row, 6), (row, 30)]) {
                    let mut pane = Pane::new(cols, rows, was.clone());
                    pane.set(is.clone());
                    pane.down((col, row), 10);
                    pane.up((col, row), 80);
                    assert!(!pane.below.here(), "{cols}x{rows} {row}: {}", pane.text());
                }
                pane.wait();
                assert!(pane.click(label).is_some(), "{cols}x{rows}");
            }
        }
    }
    assert!(moved >= 8, "{moved}");
}

// [screen.guard] [queue.person-answers]
#[test]
fn a_click_on_a_question_that_has_only_just_come_leaves_the_keys_with_the_client() {
    let samples = [
        store(),
        folders(),
        long(),
        text("What should it be called?"),
    ];
    for (cols, rows) in [(104, 39), (60, 24), (40, 30)] {
        for need in &samples {
            let height = Pane::new(cols, rows, vec![need.clone()]).stands().1;
            for row in 0..height {
                for col in (0..cols).step_by(7) {
                    let mut pane = Pane::new(cols, rows, Vec::new());
                    pane.set(vec![need.clone()]);
                    pane.down((col, row), 10);
                    pane.up((col, row), 80);
                    assert!(!pane.below.here(), "{cols}x{rows} {col} {row}");
                }
            }
            // A moment later it turns somebody to the question.
            let mut pane = Pane::new(cols, rows, vec![need.clone()]);
            let first = need.text.split(' ').next().unwrap();
            assert_eq!(pane.click(first), None);
            assert!(pane.below.here(), "{cols}x{rows}: {}", pane.text());
        }
    }
}

// [screen.guard] [queue.person-answers]
#[test]
fn a_second_click_on_an_answer_takes_no_keys_for_the_next_question() {
    for cols in [104, 60, 40] {
        let mut pane = Pane::new(cols, 39, vec![part(1)]);
        let (col, row) = pane.find("Coffee");
        assert!(pane.click("Coffee").is_some());
        pane.down((col + 2, row), 60);
        pane.up((col + 2, row), 80);
        pane.set(vec![part(2)]);
        assert!(pane.text().contains("Question 2 of 2"), "{}", pane.text());
        assert!(!pane.below.here(), "{cols}");
    }
}

// [screen.tap]
#[test]
fn a_click_counts_when_the_button_goes_up() {
    let sent = || Some(answer("store", Given::One("1".into())));
    let pane = || Pane::new(104, 39, vec![store()]);
    let on = pane().find("Postgres");
    let other = pane().find("Redis");
    let words = pane().find("Which store");
    // However long somebody holds the button, and wherever the pointer was meanwhile.
    for later in [0, 80, 10 * HOLD] {
        let mut pane = pane();
        pane.down(on, 0);
        pane.drag(other, 20);
        pane.drag((on.0 + 4, on.1), 20);
        assert_eq!(pane.lifts((on.0 + 7, on.1), later), sent());
    }
    // Whoever slides off an answer has changed their mind. The client still has the keys.
    let near = (on.0 - 2, on.1);
    for off in [near, other, words, (4, 0), (on.0 + 40, on.1), (100, 30)] {
        let mut pane = pane();
        pane.down(on, 0);
        pane.drag(off, 100);
        assert_eq!(pane.lifts(off, 50), None, "{off:?}");
        assert!(!pane.below.here(), "{off:?}");
        pane.wait();
        assert_eq!(pane.click("Postgres"), sent());
    }
    // Nobody saw it go up here, or somebody went on with something else.
    let goes_on = [
        Input::Point {
            col: on.0,
            row: on.1,
        },
        Input::Key(CHORD),
        Input::Wheel {
            by: 1,
            col: on.0,
            row: on.1,
        },
    ];
    for input in goes_on {
        let mut pane = pane();
        pane.down(on, 0);
        pane.points(input.clone(), 50);
        assert_eq!(pane.lifts(on, 50), None, "{input:?}");
    }
    let mut pane = pane();
    pane.down(on, 0);
    pane.below.resize(104, 40, pane.ms);
    pane.below.shown(pane.ms);
    assert_eq!(pane.lifts(on, 2 * HOLD), None);
}

// [screen.tap] [queue.changed]
#[test]
fn a_question_that_comes_under_the_button_gets_no_click() {
    let next = Need {
        id: "next".into(),
        ..store()
    };
    // Its other answer is another one, so the one under the pointer can mean something else.
    let changed = Need {
        seen: "2".into(),
        reply: Reply::One {
            answers: answers(&["Neither", "Postgres", "Other…"]),
        },
        ..store()
    };
    for then in [next, changed] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        let (col, row) = pane.find("Postgres");
        pane.down((col + 2, row), 0);
        pane.set(vec![then.clone()]);
        // Somebody holds the button for so long that they could have read the new one.
        let (at, _) = pane.find("Postgres");
        assert_eq!(pane.lifts((at + 2, row), 3 * HOLD), None, "{then:?}");
        assert!(!pane.below.here());
        assert_eq!(
            pane.click("Postgres"),
            Some(answer_to(&then, Given::One("1".into())))
        );
    }
}

// [screen.tap]
#[test]
fn a_drag_over_the_question_leaves_the_keys_with_the_client() {
    // A hand slips a little during a click.
    for to in [(0, 0), (3, 0), (0, 1), (4, 0), (0, 2), (30, 1)] {
        let mut pane = Pane::new(104, 39, vec![store()]);
        let (col, row) = pane.find("Which store");
        pane.down((col, row), 0);
        let at = (col + to.0, row + to.1);
        pane.drag(at, 100);
        assert_eq!(pane.lifts(at, 50), None);
        assert_eq!(pane.below.here(), to.0 <= 3 && to.1 <= 1, "{to:?}");
    }
}

// [screen.tap]
#[test]
fn a_second_click_right_after_a_slow_one_does_nothing() {
    let mut pane = Pane::new(104, 39, vec![folders()]);
    let on = pane.find("Delete the");
    let ticks = |pane: &Pane| pane.text().matches('✓').count();
    pane.down(on, 0);
    assert_eq!(ticks(&pane), 0);
    pane.up(on, 2 * HOLD);
    assert_eq!(ticks(&pane), 1, "{}", pane.text());
    pane.down(on, 80);
    pane.up(on, 80);
    assert_eq!(ticks(&pane), 1);
    pane.down(on, HOLD);
    pane.up(on, 80);
    assert_eq!(ticks(&pane), 0);

    // Nor does an Enter right after it go to the client.
    let mut pane = Pane::new(104, 39, vec![store()]);
    let on = pane.find("Postgres");
    pane.down(on, 0);
    assert!(pane.lifts(on, 2 * HOLD).is_some());
    let enter = Key::plain(Code::Enter);
    assert!(pane.below.drops(enter, pane.ms + 80));
    assert!(!pane.below.drops(enter, pane.ms + 80 + HOLD));
}

#[test]
fn a_question_cannot_draw_outside_its_rows() {
    let hostile = "\x1b[2J\x1b]0;mine\x07\x1b[1;1Hup\r\n\u{9b}31m\u{202e}gone";
    let mut need = text(hostile);
    need.detail = Some(hostile.into());
    let pane = Pane::new(104, 39, vec![need]);
    for row in pane.below.print() {
        let mut rest = row.as_str();
        while let Some(at) = rest.find(|c: char| c.is_control()) {
            rest = rest[at..]
                .strip_prefix("\x1b[")
                .expect("only its own colors and columns");
            let end = rest
                .find(|c: char| !matches!(c, '0'..='9' | ';' | ':'))
                .unwrap();
            assert!(
                matches!(rest.as_bytes()[end], b'm' | b'G' | b'K'),
                "{row:?}"
            );
            rest = &rest[end + 1..];
        }
        assert!(!row.contains('\u{202e}'), "{row:?}");
    }
}

#[test]
fn the_rows_can_belong_to_the_thread_that_reads_the_keys() {
    fn can_move<T: Send>() {}
    can_move::<Below>();
}

/// Somebody has left these words, and then their question went away.
fn kept(words: &str) -> Pane {
    let mut pane = wrote(104, words);
    pane.types(CTRL_Q);
    pane.set(Vec::new());
    pane.wait();
    pane
}

/// Somebody has written this below the question.
fn wrote(cols: u16, words: &str) -> Pane {
    let mut pane = Pane::new(cols, 40, vec![text("What should it be called?")]);
    pane.types(CTRL_Q);
    pane.types(words);
    pane
}

// [screen.select]
#[test]
fn own_words_are_selected_copied_and_cut_as_in_every_field() {
    for cols in [156, 99, 60] {
        let mut pane = wrote(cols, "fix the upload");
        assert_eq!(pane.marked(), "");
        // The line above says how much it is, and what the keys do with it.
        pane.select("the upload");
        for words in ["10 letters", "copy", "cut"] {
            assert!(pane.text().contains(words), "{cols}: {}", pane.text());
        }
        // Ctrl+C copies instead of leaving, once.
        pane.types("\x03");
        assert_eq!(pane.copied(), "the upload");
        assert_eq!(pane.copied(), "");
        assert_eq!(pane.marked(), "");
        assert!(pane.below.here());
        assert!(pane.text().contains("Copied 10 letters"), "{}", pane.text());
        pane.types("\x1b[C");
        assert!(!pane.text().contains("Copied"), "{}", pane.text());

        // A second click takes the word, and a third one the line. Cmd+C leaves them selected.
        let word = pane.find("the");
        for (later, marked) in [(HOLD, ""), (150, "the"), (150, "fix the upload")] {
            pane.down(word, later);
            pane.up(word, 60);
            assert_eq!(pane.marked(), marked);
        }
        pane.types("\x1b[99;9u");
        assert_eq!(pane.copied(), "fix the upload");
        assert_eq!(pane.marked(), "fix the upload");
        assert!(pane.text().contains("Copied 14 letters"), "{}", pane.text());
        pane.down(word, 2 * HOLD);
        pane.up(word, 60);
        assert!(!pane.text().contains("Copied"), "{}", pane.text());
        pane.types("\x1b[99;9u");
        assert_eq!((pane.copied(), pane.marked()), ("".into(), "".into()));
        assert!(pane.below.here());

        // The keys select from the cursor on. What is cut comes back where the cursor is.
        pane.types("\x1b[1;2C\x1b[1;2C\x1b[1;2C\x1b[1;2C");
        assert_eq!(pane.marked(), "the ");
        pane.types("\x18");
        assert_eq!(pane.copied(), "the ");
        assert!(pane.text().contains("fix upload"), "{}", pane.text());
        assert!(pane.text().contains("put back"), "{}", pane.text());
        pane.types("\x19");
        let sent = pane.types("\r");
        assert_eq!(sent, [answer("name", Given::Text("fix the upload".into()))]);
        assert_eq!(pane.copied(), "");
    }
}

// [screen.select] [screen.tap]
#[test]
fn the_words_about_a_selection_do_what_their_keys_do() {
    let mut pane = wrote(104, "fix the upload");
    pane.select("the ");
    pane.tap("copy", HOLD);
    assert_eq!(
        (pane.copied(), pane.marked()),
        ("the ".into(), "the ".into())
    );
    // Whoever goes on tapping means the first word that stood there.
    pane.tap("cut", HOLD);
    assert_eq!(pane.copied(), "the ");
    let back = pane.find("put back");
    for _ in 0..4 {
        pane.down(back, 200);
        pane.up(back, 50);
    }
    assert!(pane.text().contains("fix upload"), "{}", pane.text());
    pane.tap("put back", HOLD);
    assert!(pane.text().contains("fix the upload"), "{}", pane.text());

    pane.select("upload");
    pane.tap("deselect", HOLD);
    assert_eq!(pane.marked(), "");
    // Where the words were, a late tap closes nothing.
    assert!(pane.below.here() && pane.below.busy());
    assert!(pane.text().contains("fix the upload"));
}

// [screen.select] [queue.person-answers]
#[test]
fn escape_and_the_way_back_to_the_client_end_a_selection_first() {
    let mut pane = Pane::new(104, 39, vec![store()]);
    pane.types(CTRL_Q);
    pane.types("a third one");
    pane.select("third");
    pane.types(ESC);
    assert_eq!(pane.marked(), "");
    assert!(pane.below.queue.writing);
    // From here on it goes back as it does without a selection.
    pane.types(ESC);
    assert!(!pane.below.queue.writing && pane.below.here());

    let mut pane = wrote(104, "fix the upload");
    pane.select("upload");
    pane.types(CTRL_Q);
    assert!(!pane.below.here());
    assert_eq!(pane.marked(), "");
    // The client has the keys, so a drag over the words takes nothing by itself.
    let (col, row) = pane.find("fix");
    pane.drag((col, row), HOLD);
    pane.drag((col + 4, row), 100);
    assert_eq!((pane.marked(), pane.below.here()), ("".into(), false));
    pane.types(CTRL_Q);
    assert_eq!(pane.marked(), "");
    assert_eq!(
        pane.types("!\r"),
        [answer("name", Given::Text("fix the upload!".into()))]
    );
}

// [screen.select] [queue.person-answers]
#[test]
fn a_letter_only_replaces_words_that_somebody_sees_selected() {
    let begun = |need: &Need| {
        let mut pane = Pane::new(104, 39, vec![need.clone()]);
        pane.types(CTRL_Q);
        pane.types("fix the upload");
        pane.select("upload");
        pane.wait();
        pane
    };
    for need in [store(), text("What is next?")] {
        // The daemon doesn't take the answer, so its words are back.
        let mut pane = begun(&need);
        let asked = pane.types("\r");
        pane.hears(&asked[0], refused(Refusal::Failed, "Vapor didn't reply."));
        pane.wait();
        pane.types(CTRL_Q);
        pane.types("s");
        assert!(pane.text().contains("fix the uploads"), "{}", pane.text());
        // Somebody looks at another answer or at the client, and then writes on.
        for keys in ["\ts", "\t\x1b[200~s\x1b[201~", "\t\x11\x11s"] {
            let mut pane = begun(&need);
            pane.types(keys);
            let text = pane.text();
            assert!(text.contains("fix the uploads"), "{keys:?}: {text}");
        }
    }
}

// [screen.select]
#[test]
fn what_was_copied_comes_back_with_its_key() {
    let long = "a line of the log\n".repeat(20);
    let mut pane = wrote(104, "see ");
    pane.types(&format!("\x1b[200~{long}\x1b[201~"));
    pane.types("first ");
    pane.types("\x01\x01\x03");
    assert_eq!(pane.copied(), format!("see {long}first "));
    // The long part is folded again, and the words around it aren't.
    let own = "see [paste · 20 lines]first";
    let text = |pane: &Pane| flat(&pane.text());
    assert_eq!(text(&pane).matches(own).count(), 1, "{}", pane.text());
    pane.types("\x19");
    assert!(
        text(&pane).contains(&format!("{own} {own}")),
        "{}",
        pane.text()
    );
}

// [screen.select] [screen.tap]
#[test]
fn a_click_ends_the_note_about_a_copy() {
    let mut pane = wrote(104, "fix the upload");
    let notes = |pane: &Pane| pane.text().contains("Copied 6 letters");
    pane.select("upload");
    pane.types("\x03");
    assert!(notes(&pane), "{}", pane.text());
    let on = pane.find("What should");
    pane.down(on, HOLD);
    assert!(notes(&pane), "{}", pane.text());
    pane.up(on, 80);
    assert!(!notes(&pane), "{}", pane.text());

    // Whoever taps twice hasn't read it yet, however long the second tap takes.
    let mut pane = wrote(104, "fix the upload");
    pane.select("upload");
    let (col, row) = pane.find("copy");
    pane.tap("copy", HOLD);
    assert!(notes(&pane), "{}", pane.text());
    pane.down((col + 1, row), 150);
    pane.up((col + 1, row), 2 * HOLD);
    assert!(notes(&pane), "{}", pane.text());
}

// [screen.select]
#[test]
fn a_click_on_a_folded_paste_opens_it() {
    let mut pane = wrote(104, "see ");
    let long = "a line of the log\n".repeat(20);
    pane.types(&format!("\x1b[200~{long}\x1b[201~"));
    let label = "[paste · 20 lines]";
    // It stays folded while the button is down.
    let (col, row) = pane.find(label);
    let at = (col + 3, row);
    pane.down(at, 2 * HOLD);
    assert!(pane.text().contains(label), "{}", pane.text());
    pane.up(at, 60);
    assert!(!pane.text().contains("[paste"), "{}", pane.text());
    assert!(pane.text().contains("a line of the log"), "{}", pane.text());
    // Other letters stand there now, so the next click is no second one.
    pane.down(at, 100);
    assert_eq!(pane.marked(), "", "{}", pane.text());
}

// [screen.select]
#[test]
fn a_button_that_goes_up_elsewhere_selects_up_to_there() {
    let mut pane = wrote(104, "fix the upload");
    let (from, to) = (pane.find("the"), pane.find("load"));
    pane.down(from, HOLD);
    // The steps in between never arrived.
    pane.up(to, 200);
    assert_eq!(pane.marked(), "the upl");
}

// [screen.select]
#[test]
fn a_press_ends_when_the_words_can_move() {
    let key = |pane: &mut Pane| {
        let input = Input::Key(Key::plain(Code::Char('!')));
        assert_eq!(pane.below.input(input, pane.ms), None);
    };
    let size = |pane: &mut Pane| {
        pane.cols = 99;
        pane.below.resize(99, 40, pane.ms);
    };
    let leave = |pane: &mut Pane| pane.below.leave();
    for moves in [&key as &dyn Fn(&mut Pane), &size, &leave] {
        let mut pane = wrote(104, "fix the upload");
        let (col, row) = pane.find("the");
        pane.down((col, row), HOLD);
        moves(&mut pane);
        pane.below.shown(pane.ms);
        pane.drag((col + 5, row), 200);
        assert_eq!(pane.marked(), "");
        // The next press isn't the second one at this place either.
        pane.down((col, row), 100);
        assert_eq!(pane.marked(), "");
    }
}

// [screen.select]
#[test]
fn a_still_pointer_selects_nothing_when_the_rows_move_under_it() {
    // In a low window, the press itself makes room for the answers.
    let grows = |rows: u16| {
        let mut pane = Pane::new(82, rows, vec![folders()]);
        pane.types(CTRL_Q);
        pane.types("use the old one");
        pane.types(CTRL_Q);
        // The daemon has something new, so these are only the rows that the client can spare.
        pane.set(vec![Need {
            since: NOW,
            ..folders()
        }]);
        let down = Input::Wheel {
            by: 20,
            col: 3,
            row: 1,
        };
        pane.points(down, 100);
        pane
    };
    let another = |cols: u16, rows: u16, was: &[Need]| {
        let mut pane = Pane::new(cols, rows, was.to_vec());
        pane.types(CTRL_Q);
        pane.types("use the old one");
        pane
    };
    let (one, two) = ([store()], [store(), folders()]);
    let mut panes: Vec<_> = (LOWEST..=16).map(|rows| (grows(rows), None)).collect();
    for (cols, rows) in [(104, 39), (80, 24), (60, 40)] {
        panes.push((another(cols, rows, &one), Some(two.to_vec())));
        panes.push((another(cols, rows, &two), Some(one.to_vec())));
    }
    let (mut pressed, mut brought) = (0, 0);
    for (mut pane, then) in panes {
        if !pane.text().contains("old one") {
            continue;
        }
        let height = pane.stands().1;
        let (col, row) = pane.find("old one");
        pane.down((col, row), HOLD);
        let moved = if let Some(then) = then {
            pane.set(then);
            &mut brought
        } else {
            &mut pressed
        };
        // These rows end where the terminal ends, and the hand is still.
        let now = pane.stands().1;
        *moved += u32::from(now != height);
        pane.up((col, (row + now).saturating_sub(height)), 80);
        assert_eq!(pane.marked(), "", "{height} {now}: {}", pane.text());
        pane.types("X");
        let field = pane.below.queue.field().unwrap();
        assert_eq!(field.text(), "use the Xold one", "{height} {now}");
    }
    assert!(pressed > 0 && brought > 2, "{pressed} {brought}");
}

// [screen.select]
#[test]
fn a_quick_press_on_another_word_puts_the_cursor_there() {
    let mut pane = wrote(104, "fix the upload");
    let (fix, upload) = (pane.find("fix"), pane.find("upload"));
    pane.down(fix, HOLD);
    pane.up(fix, 60);
    pane.down(upload, 200);
    pane.up(upload, 60);
    assert_eq!(pane.marked(), "");
    pane.types("X");
    assert!(pane.text().contains("fix the Xupload"), "{}", pane.text());
}

// [screen.select]
#[test]
fn a_wheel_that_turns_during_a_drag_does_not_end_it() {
    let mut pane = wrote(104, "fix the upload");
    let (col, row) = pane.find("upload");
    let wheel = |pane: &mut Pane, by, col| pane.points(Input::Wheel { by, col, row }, 100);
    pane.down((col, row), HOLD);
    wheel(&mut pane, 1, col);
    wheel(&mut pane, -1, col);
    assert_eq!(pane.marked(), "");
    pane.drag((col + 4, row), 100);
    assert_eq!(pane.marked(), "uploa");
    // The pointer went on, and nobody said so before the wheel turned.
    wheel(&mut pane, 1, col + 2);
    assert_eq!(pane.marked(), "upl");
    pane.up((col + 2, row), 50);
    assert_eq!(pane.marked(), "upl");

    // In a low pane, it brings other words under a pointer that stands still.
    let asks = "What should it be called?\nIt is new.\nIt stands in a menu.\nIt has no name.";
    let mut pane = Pane::new(60, 12, vec![text(asks)]);
    pane.types(CTRL_Q);
    pane.types("\x1b[200~one\ntwo\nthree\nfour\nfive\x1b[201~");
    let (col, row) = pane.find("four");
    let last = pane.find("five");
    pane.down((last.0 + 4, last.1), HOLD);
    pane.drag((col, row), 200);
    // The blank after a word stands for the end of its line.
    assert_eq!(pane.marked(), "four |five", "{}", pane.text());
    pane.points(Input::Wheel { by: -1, col, row }, 100);
    assert_eq!(pane.marked(), "three |four ", "{}", pane.text());
    pane.up((col, row), 50);
    pane.types("\x03");
    assert_eq!(pane.copied(), "three\nfour\nfive");
}

// [screen.select] [queue.answer-once]
#[test]
fn words_whose_question_is_gone_can_be_copied() {
    let mut pane = wrote(104, "fix the upload");
    pane.set(Vec::new());
    pane.wait();
    assert!(pane.text().contains("Esc close"), "{}", pane.text());
    pane.types("\x01\x01");
    assert_eq!(pane.marked(), "fix the upload");
    pane.types("\x03");
    assert_eq!(pane.copied(), "fix the upload");
    assert!(pane.below.here());
    assert!(pane.text().contains("Copied 14 letters"), "{}", pane.text());
    pane.select("upload");
    pane.types(ESC);
    assert!(pane.text().contains("fix the upload"), "{}", pane.text());
    pane.types(ESC);
    assert!(!pane.text().contains("fix the upload"), "{}", pane.text());
}

// [screen.select]
#[test]
fn a_pointer_beyond_own_words_brings_the_rows_that_come_next() {
    let mut pane = wrote(104, "");
    let lines: Vec<String> = (0..20).map(|n| format!("row {n:02}")).collect();
    // A longer paste would be folded.
    for part in lines.chunks(5) {
        let more = if part[0] == lines[0] { "" } else { "\n" };
        pane.types(&format!("\x1b[200~{more}{}\x1b[201~", part.join("\n")));
    }
    let last = pane.find("row 19");
    pane.down(last, HOLD);
    let first = |pane: &Pane| {
        let text = pane.text();
        let at = text.find("row ").unwrap_or_else(|| panic!("{text}")) + 4;
        text[at..at + 2].parse::<u16>().unwrap()
    };
    let top = first(&pane);
    assert!(top > 5, "{}", pane.text());
    // One more row at once, and then one at a time.
    pane.drag((last.0, 1), 300);
    assert_eq!(first(&pane), top - 1);
    assert!(!pane.below.pull(pane.ms + 10));
    let mut times = 1;
    while pane.below.pull(pane.ms + 60) {
        pane.ms += 60;
        pane.below.shown(pane.ms);
        times += 1;
        assert!(times < 60);
    }
    assert_eq!((first(&pane), times), (0, top));
    pane.up((last.0, 1), 100);
    pane.types("\x03");
    assert_eq!(pane.copied(), format!("{}\nr", lines[..19].join("\n")));
}

#[derive(Debug, Clone)]
enum Step {
    Types(&'static str),
    Tap(u16, u16),
    Press(u16, u16),
    Drag(u16, u16),
    Lift(u16, u16),
    Wheel(i16),
    Size(u16, u16),
    Needs(Vec<usize>),
    Details(bool),
    Take(usize),
    Leave,
    Pause(u64),
    /// The daemon's word on the oldest request that waits for it.
    Reply(bool),
}

fn samples() -> Vec<Need> {
    let long = "Every step of a plan that nobody can read on one page. ".repeat(60);
    let yes = Reply::One {
        answers: answers(&["Yes", "No"]),
    };
    vec![
        folders(),
        store(),
        text("Which name?"),
        Need {
            care: true,
            ..need("care", "Spend 40 dollars?", yes.clone())
        },
        Need {
            unchecked: true,
            until: Some(NOW + 9),
            ..need("unchecked", &long, yes)
        },
        native("own", "Which store?", &["Redis", "Other…"]),
        part(1),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let keys = [
        CTRL_Q,
        F6,
        "\r",
        ESC,
        RIGHT,
        DOWN,
        "\x1b[A",
        "\x1b[D",
        "\x1b[5~",
        "\x1b[6~",
        "\t",
        " ",
        "a",
        "l",
        "\x7f",
        "\x03",
        "\x1b[113;5u",
        "\x1b[200~two\nlines\x1b[201~",
        "語",
        // What selects, cuts, and puts back.
        "\x01",
        "\x18",
        "\x19",
        "\x1b[1;2D",
        "\x1b[1;2A",
    ];
    prop_oneof![
        8 => prop::sample::select(keys.to_vec()).prop_map(Step::Types),
        2 => (0..160u16, 0..30u16).prop_map(|(col, row)| Step::Tap(col, row)),
        1 => (0..160u16, 0..30u16).prop_map(|(col, row)| Step::Press(col, row)),
        2 => (0..160u16, 0..30u16).prop_map(|(col, row)| Step::Drag(col, row)),
        1 => (0..160u16, 0..30u16).prop_map(|(col, row)| Step::Lift(col, row)),
        1 => (-4..5i16).prop_map(Step::Wheel),
        1 => (1..180u16, 1..60u16).prop_map(|(cols, rows)| Step::Size(cols, rows)),
        1 => prop::sample::subsequence((0..7).collect::<Vec<_>>(), 0..=7).prop_map(Step::Needs),
        1 => any::<bool>().prop_map(Step::Details),
        1 => (0..7usize).prop_map(Step::Take),
        1 => Just(Step::Leave),
        2 => (0..2 * HOLD).prop_map(Step::Pause),
        1 => any::<bool>().prop_map(Step::Reply),
    ]
}

/// Everything that somebody has written here and that can still be read or sent.
fn written(queue: &Queue) -> Vec<String> {
    let left = queue.finished.iter().map(|left| &left.field);
    let sent = queue.sent.iter().filter_map(|sent| sent.field.as_ref());
    let fields = queue.written.values().chain(left).chain(sent);
    let texts = fields.map(|field| field.text().to_owned());
    texts.filter(|text| !text.is_empty()).collect()
}

/// Whatever happens, the client keeps rows, the keys go to something that is on screen, and an
/// answer is for a question that this session asks. A click that sends anything is on a row of
/// the terminal that has shown the same words for a moment. Only the person, or an answer that
/// the daemon took, ends what somebody wrote.
fn walk(cases: u32) {
    let config = ProptestConfig {
        cases,
        max_shrink_iters: 2_000,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    proptest!(config, |(steps in prop::collection::vec(step(), 1..60))| {
        let samples = samples();
        let (mut cols, mut rows) = (104, 39);
        let mut pane = Pane::new(cols, rows, samples.clone());
        let mut asks: Vec<_> = samples.iter().map(super::version).collect();
        let line = |row: &String, cols: u16| {
            let mut screen = VtScreen::new(2, cols.into(), 0);
            screen.feed(format!("{row}\x1b[2;1H").as_bytes());
            let lines = screen.visible_lines();
            assert!(lines[1].trim().is_empty(), "{cols}: {row:?}");
            // The highlight goes from row to row, and their words stay where they are.
            lines[0].trim_end().replace(['▸', '❯'], " ")
        };
        // What each row of the terminal shows, which words these are, and since when.
        let mut stood: HashMap<u16, (String, String, u64)> = (rows - pane.below.height()..)
            .zip(pane.below.print())
            .map(|(at, row)| {
                let words = line(&row, cols);
                (at, (row, words, pane.ms - HOLD))
            })
            .collect();
        let mut pressed = None;
        let mut requests = Vec::new();
        for step in steps {
            let first = rows - pane.below.height();
            let mut lost = written(&pane.below.queue);
            // One key or click is about one text. An answer that has arrived takes its own along.
            let mut takes = 0;
            let done = pane.below.queue.sent.iter().filter(|sent| sent.taken);
            let mut done: Vec<_> = done.filter_map(|sent| sent.words.clone()).collect();
            if let Step::Types(_) | Step::Tap(..) | Step::Lift(..) = step {
                takes = 1;
            }
            if let Step::Tap(_, row) | Step::Press(_, row) = step {
                pressed = Some((first + row, pane.ms));
            }
            let lifted = match step {
                Step::Tap(_, row) | Step::Lift(_, row) => Some(first + row),
                _ => None,
            };
            let resized = matches!(step, Step::Size(..));
            let input = match step {
                Step::Types(keys) => {
                    let mut inputs = Vec::new();
                    pane.keys.feed(keys.as_bytes(), &mut inputs);
                    pane.keys.settle(&mut inputs);
                    inputs.pop()
                }
                Step::Tap(col, row) => {
                    // Nothing goes out before the button does.
                    let press = pane.below.input(Input::Press { col, row }, pane.ms);
                    prop_assert_eq!(press, None);
                    Some(Input::Release { col, row })
                }
                Step::Press(col, row) => Some(Input::Press { col, row }),
                Step::Drag(col, row) => Some(Input::Drag { col, row }),
                Step::Lift(col, row) => Some(Input::Release { col, row }),
                Step::Wheel(by) => Some(Input::Wheel { by, col: 3, row: 1 }),
                Step::Size(to_cols, to_rows) => {
                    (cols, rows) = (to_cols, to_rows);
                    pane.cols = cols;
                    pane.below.resize(cols, rows, pane.ms);
                    None
                }
                Step::Needs(at) => {
                    let needs: Vec<_> = at.iter().map(|at| samples[*at].clone()).collect();
                    asks = needs.iter().map(super::version).collect();
                    pane.set(needs);
                    None
                }
                Step::Details(show) => {
                    pane.below.details(show.then(details), pane.ms);
                    None
                }
                Step::Take(at) => {
                    pane.below.take(Some(&samples[at].id), pane.ms);
                    None
                }
                Step::Leave => {
                    pane.below.leave();
                    None
                }
                Step::Pause(ms) => {
                    pane.ms += ms;
                    pane.below.pull(pane.ms);
                    pane.below.tick(NOW + pane.ms / 1000, pane.ms);
                    None
                }
                Step::Reply(_) if requests.is_empty() => None,
                Step::Reply(takes) => {
                    let request: HomeRequest = requests.remove(0);
                    let reply = if takes {
                        let sent = pane.below.queue.sent.iter();
                        done.extend(sent.filter_map(|sent| sent.words.clone()));
                        HomeReply::Done
                    } else {
                        refused(Refusal::Failed, "Vapor didn't reply.")
                    };
                    pane.below.reply(&request, reply, pane.ms);
                    None
                }
            };
            let asked = input.and_then(|input| pane.below.input(input, pane.ms));
            if let (Some(up), Some((down, at)), Some(_)) = (lifted, pressed, &asked) {
                // In a narrow window, the blank row below an answer belongs to it.
                let near = |row: u16| row.checked_sub(1).filter(|_| cols <= 50);
                let on = [down, up].into_iter().flat_map(|row| [Some(row), near(row)]);
                let still = |(.., since): &(String, String, u64)| since + HOLD <= at;
                let on = on.flatten().filter_map(|row| stood.get(&row));
                prop_assert!(on.clone().any(still), "{asked:?} at {at}: {:?}", on.collect::<Vec<_>>());
            }
            match &asked {
                None => {}
                Some(HomeRequest::Answer { need, seen, .. }) => {
                    prop_assert!(asks.contains(&(need.clone(), seen.clone())), "{asked:?}");
                }
                Some(HomeRequest::Later { need }) => {
                    prop_assert!(asks.iter().any(|(id, _)| id == need), "{asked:?}");
                }
                Some(_) => prop_assert!(false, "{asked:?}"),
            }
            requests.extend(asked);
            for text in written(&pane.below.queue) {
                if let Some(at) = lost.iter().position(|lost| *lost == text) {
                    lost.swap_remove(at);
                }
            }
            lost.retain(|text| !done.contains(text));
            prop_assert!(lost.len() <= takes, "{lost:?}");
            prop_assert!(pane.below.copied().is_none_or(|text| !text.is_empty()));
            // The rows show everything that has changed.
            let shows = pane.below.print();
            pane.below.place(false);
            prop_assert_eq!(&shows, &pane.below.print());
            let height = pane.below.height();
            prop_assert!(height == 0 || rows >= LOWEST && height <= rows - 2);
            prop_assert!(!pane.below.here() || height > 0);
            prop_assert_eq!(shows.len(), usize::from(height));
            // The daemon hears of a question only while that stands there.
            let stand = pane.below.has_question() && pane.below.queue.finished().is_none();
            prop_assert_eq!(pane.below.needs().count() > 0, stand && !asks.is_empty());
            stood.retain(|row, _| (rows - height..rows).contains(row));
            for (at, row) in (rows - height..rows).zip(shows) {
                let was = stood.get(&at);
                // The same bytes can wrap at a new width.
                if !resized && was.is_some_and(|(was, ..)| *was == row) {
                    continue;
                }
                let words = line(&row, cols);
                let since = was.filter(|(_, was, _)| *was == words);
                let since = since.map_or(pane.ms, |(.., since)| *since);
                stood.insert(at, (row, words, since));
            }
            pane.below.shown(pane.ms);
        }
    });
}

#[test]
fn any_input_leaves_a_whole_card() {
    walk(32);
}

#[test]
#[ignore = "It takes too long in a debug build. The speed test's build runs it."]
fn any_input_leaves_a_whole_card_on_thousands_of_days() {
    walk(1_500);
}
