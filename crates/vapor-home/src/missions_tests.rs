// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::layout::{Scroll, Stack, What};
use crate::view::Which;
use proptest::prelude::*;
use vapor_proto::home::{
    Client, Effort, Family, Group, LineKind, LogKind, LogLine, Moment, MomentKind, MomentLine,
    Recent, Role,
};

/// Tuesday, 22 December 2026, 18:00 UTC.
const NOW: u64 = 1_797_962_400;

fn cx(width: u16) -> Cx {
    Cx {
        width,
        rows: 20,
        focused: true,
        now: NOW,
        utc_offset: 0,
        room: None,
        tall: false,
        tiles: false,
        beside: None,
    }
}

fn session(id: &str, title: &str, order: u32, role: Role) -> Session {
    Session {
        id: id.into(),
        title: title.into(),
        client: Client::Codex,
        family: Some(Family::Sol),
        effort: Some(Effort::High),
        folder: "/src/vapor".into(),
        state: SessionState::Working,
        place: Place::Rex {
            group: "missions".into(),
            tab: id.into(),
            order,
        },
        started: NOW - 900,
        updated: NOW - 120,
        summary: String::new(),
        mission: None,
        role: Some(role),
        login: None,
        launch: None,
        cut_off: false,
        uses_current_settings: false,
        branch: None,
    }
}

fn mission(id: &str, title: &str, state: MissionState) -> Mission {
    Mission {
        id: id.into(),
        title: title.into(),
        brief: "\nShip the new version.\nMore.".into(),
        folder: "/src/vapor".into(),
        state,
        status: String::new(),
        next_check: None,
        chat: Some(format!("{id}-chat")),
        workers: Vec::new(),
        waiting: Vec::new(),
        log: Vec::new(),
        updated: NOW - 3 * 86_400,
        code: String::new(),
        fuel: None,
        limit: None,
        models: Vec::new(),
        every: None,
    }
}

/// Rex shows the chats of `ship` and `docs` in this order. `old` has no pane.
fn home() -> Home {
    let mut home = Home::empty();
    home.groups = ["sessions", "missions"]
        .map(|id| Group {
            id: id.into(),
            name: id.into(),
            ours: true,
        })
        .into();
    home.sessions = vec![
        session("docs-chat", "Docs", 7, Role::Chat),
        session("ship-chat", "Ship 0.8", 3, Role::Chat),
        session(
            "ship-w1",
            "Fix the two failing screen tests",
            0,
            Role::Worker,
        ),
    ];
    let mut ship = mission("ship", "Ship 0.8", MissionState::Working);
    ship.status = "The parser is merged. One worker is fixing two screen tests.".into();
    ship.next_check = Some(NOW + 1_200);
    ship.workers = vec!["ship-w1".into(), "ship-w0".into()];
    ship.log = vec![
        LogLine {
            at: NOW - 240,
            kind: LogKind::Decision,
            by: "Manager".into(),
            text: "Started w1 for the screen tests.".into(),
        },
        LogLine {
            at: NOW - 7_300,
            kind: LogKind::Problem,
            by: "Worker 0".into(),
            text: "The build\nfailed.".into(),
        },
    ];
    let mut docs = mission("docs", "Docs", MissionState::Resting);
    docs.next_check = Some(NOW + 40 * 3_600);
    home.missions = vec![
        mission("gone", "Last year", MissionState::Archived),
        mission("old", "Another", MissionState::Paused),
        docs,
        ship,
    ];
    home
}

/// A pane with this many rows for the missions while their list is closed.
fn tall(width: u16, room: u16) -> Cx {
    Cx {
        room: Some(room),
        ..cx(width)
    }
}

fn draw(part: &Missions, home: &Home, width: u16) -> String {
    text(&part.lines(home, &cx(width)))
}

fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let mark = if line.marked { ">" } else { " " };
        let text = format!("{mark}{}{}", " ".repeat(line.indent.into()), line.text());
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn press(part: &mut Missions, home: &Home, codes: &[Code]) -> Did {
    let mut did = Did::Done;
    for code in codes {
        did = part.key(Key::plain(*code), home, &cx(76));
    }
    did
}

// [missions.list]
#[test]
fn the_list_follows_rex_and_says_how_each_mission_goes() {
    let home = home();
    let mut part = Missions::default();
    assert_eq!(draw(&part, &home, 76), ">2 missions active / 1 paused");
    press(&mut part, &home, &[Code::Enter]);
    assert!(part.open());
    assert_eq!(
        draw(&part, &home, 76),
        " 2 missions active / 1 paused

>● Ship 0.8  1 worker
   The parser is merged. One worker is fixing two screen tests.  check in 20m
 ○ Docs
   Ship the new version.  check Thu 10am
 ○ Another  paused
   Ship the new version.

 Archived  1"
    );
}

#[test]
fn a_pane_with_rows_to_spare_shows_every_mission_under_the_count() {
    let mut home = home();
    let part = Missions::default();
    // The count, and three rows for each of the three missions that aren't archived.
    assert_eq!(
        text(&part.lines(&home, &tall(48, 10))),
        ">2 missions active / 1 paused

 ● Ship 0.8  1 worker
   The parser is merged. One worker is fixing tw…

 ○ Docs  check Thu 10am
   Ship the new version.

 ○ Another  paused
   Ship the new version."
    );
    // No text and no state makes it higher.
    home.missions[3].status = "Many words. ".repeat(40);
    home.missions[2].state = MissionState::NeedsYou;
    home.missions[1].brief.clear();
    let lines = part.lines(&home, &tall(56, 10));
    assert_eq!(lines.len(), 10);
    assert!(text(&lines).contains("Docs  needs you"));
}

#[test]
fn with_fewer_rows_a_mission_loses_the_empty_one_and_then_its_last_word() {
    let home = home();
    let lines = |rows| text(&Missions::default().lines(&home, &tall(76, rows)));
    let close = ">2 missions active / 1 paused

 ● Ship 0.8  1 worker
   The parser is merged. One worker is fixing two screen tests.  check in 20m
 ○ Docs
   Ship the new version.  check Thu 10am
 ○ Another  paused
   Ship the new version.";
    let titles = ">2 missions active / 1 paused

 ● Ship 0.8  1 worker  check in 20m
 ○ Docs  check Thu 10am
 ○ Another  paused";
    assert_eq!([lines(9), lines(8)], [close, close]);
    assert_eq!([lines(7), lines(5)], [titles, titles]);
    assert_eq!(lines(4), ">2 missions active / 1 paused");
    // Whatever the form, the highlight comes to every row that is there.
    for (rows, stops) in [(10, 4), (8, 4), (5, 4), (4, 1)] {
        let (pane, mut part) = (tall(76, rows), Missions::default());
        let mut marked = Vec::new();
        loop {
            let lines = part.lines(&home, &pane).into_iter();
            marked.extend(lines.filter(|line| line.marked).map(|line| line.key));
            if part.key(Key::plain(Code::Down), &home, &pane) == Did::Pass {
                break;
            }
        }
        let all = ["missions", "ship", "docs", "old"];
        assert_eq!(marked, all[..stops], "{rows}");
    }
}

#[test]
fn a_mission_under_the_count_opens_like_one_in_the_list() {
    let home = home();
    let mut part = Missions::default();
    let pane = tall(48, 20);
    let press = |part: &mut Missions, code| part.key(Key::plain(code), &home, &pane);
    let marked = |part: &Missions, pane: &Cx| {
        let lines = part.lines(&home, pane).into_iter();
        let marked: Vec<_> = lines.filter(|l| l.marked).map(|l| l.key).collect();
        marked.join(" ")
    };
    assert_eq!(press(&mut part, Code::Up), Did::Pass);
    assert_eq!(press(&mut part, Code::Down), Did::Done);
    assert_eq!(press(&mut part, Code::Enter), open_session("ship"));
    let tapped = part.tap(&Tap("mission old".into()), &home, &pane);
    assert_eq!(tapped, open_session("old"));
    assert_eq!((marked(&part, &pane).as_str(), part.open()), ("old", false));
    assert_eq!(press(&mut part, Code::Down), Did::Pass);
    assert_eq!(press(&mut part, Code::Char('p')), Did::Pass);

    // Right shows what can be done with it, and Esc goes back to it.
    assert_eq!(press(&mut part, Code::Right), Did::Done);
    assert!(part.open() && draw(&part, &home, 48).contains(" Resume "));
    assert_eq!(press(&mut part, Code::Esc), Did::Done);
    assert_eq!((marked(&part, &pane).as_str(), part.open()), ("old", false));

    // In a pane that lost the rows, the count is there alone.
    assert_eq!(marked(&part, &cx(48)), "missions");
    let down = Key::plain(Code::Down);
    assert_eq!(part.key(down, &home, &cx(48)), Did::Pass);
}

#[test]
fn right_on_the_count_goes_to_the_sessions_when_they_stand_beside_it() {
    let home = home();
    let mut part = Missions::default();
    let mut pane = cx(48);
    pane.tiles = true;
    let right = Key::plain(Code::Right);
    assert_eq!(part.key(right, &home, &pane), Did::Pass);
    assert_eq!(part.key(right, &home, &cx(48)), Did::Done);
    assert!(part.open());
}

// [missions.list]
#[test]
fn right_shows_the_brief_workers_the_log_and_what_can_be_done() {
    let home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    let shown = draw(&part, &home, 76);
    let ship: Vec<_> = shown.lines().skip(2).take(10).collect();
    assert_eq!(
        ship,
        [
            ">● Ship 0.8  1 worker",
            "   The parser is merged. One worker is fixing two screen tests.  check in 20m",
            "   Ship the new version.",
            "   More.",
            "   ● Fix the two failing screen tests  Sol high  2m",
            "   4m   Manager   Started w1 for the screen tests.",
            "   2h   Worker 0  The build failed.",
            "    Open    Pause    Archive",
            "",
            " ○ Docs",
        ]
    );
    let phone = draw(&part, &home, 38);
    let line = "\n   4m   Started w1 for the screen tests.\n";
    assert!(phone.contains(line), "{phone}");
    // Down goes through the workers, and moving on closes what was shown.
    let Did::And(Then::Ask(ask)) = press(&mut part, &home, &[Code::Down, Code::Enter]) else {
        panic!("Enter opens the worker");
    };
    assert_eq!(
        ask,
        HomeRequest::Open {
            session: "ship-w1".into(),
            from: None
        }
    );
    press(&mut part, &home, &[Code::Down]);
    assert!(draw(&part, &home, 76).contains(">○ Docs"));
    assert!(!draw(&part, &home, 76).contains("Pause"));
    // The manager of this one has said nothing yet.
    press(&mut part, &home, &[Code::Right]);
    let shown = draw(&part, &home, 76);
    let docs: Vec<_> = shown.lines().skip_while(|row| *row != ">○ Docs").collect();
    assert_eq!(
        docs[1..4],
        [
            "   Ship the new version.  check Thu 10am",
            "   More.",
            "    Open    Pause    Archive",
        ]
    );
}

/// What `ship-w1` did last: a command that printed this many lines.
fn ran(lines: usize) -> Recent {
    let line = |n| MomentLine {
        kind: LineKind::Plain,
        text: format!("screen test {n} passed"),
    };
    Recent {
        session: "ship-w1".into(),
        seq: 1,
        moments: vec![Moment {
            at: NOW - 60,
            kind: MomentKind::Ran,
            open: false,
            text: "cargo test screen".into(),
            lines: (0..lines).map(line).collect(),
            added: None,
            removed: None,
        }],
        more: false,
    }
}

/// The preview, as wide as this.
fn beside(width: u16, rows: u16) -> Cx {
    Cx {
        rows,
        focused: false,
        ..cx(width)
    }
}

#[test]
fn the_preview_tells_the_whole_story() {
    let mut home = home();
    home.recent = vec![ran(3)];
    let part = Missions::default();
    let lines = part.preview("ship", &home, &beside(72, 60));
    let shown = text(&lines);
    let rows: Vec<_> = shown.lines().collect();
    assert_eq!(
        rows[..9],
        [
            " ● Ship 0.8  check in 20m",
            "   /src/vapor   1 worker",
            "",
            "   Ship the new version.",
            "   More.",
            "",
            "   The parser is merged. One worker is fixing two screen tests.",
            "",
            " ● Fix the two failing screen tests  2m",
        ]
    );
    let worker = home.session("ship-w1").unwrap();
    let small = beside(72, WORKER.0);
    let worker = tiles::preview(worker, home.recent("ship-w1"), &[], &home, &small);
    assert_eq!(text(&lines[8..][..worker.len()]), text(&worker));
    assert!(shown.contains("cargo test screen"), "{shown}");
    assert_eq!(
        rows[28..],
        [
            "",
            "",
            "    5:56pm  Manager   Started w1 for the screen tests.",
            "    3:58pm  Worker 0  The build",
            "                      failed.",
        ]
    );
    assert!(lines.iter().all(|line| line.key == "ship"));
    assert_eq!(part.preview("missions", &home, &beside(72, 60)), []);
}

#[test]
fn a_worker_that_waits_stands_between_the_others_and_the_log() {
    let mut home = home();
    home.missions[3].waiting = vec!["w2 waits for w1: Add the tests".into()];
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    let list = draw(&part, &home, 76);
    let preview = text(&part.preview("ship", &home, &beside(72, 60)));
    for shown in [list, preview] {
        let rows: Vec<_> = shown.lines().filter(|row| !row.trim().is_empty()).collect();
        let row = |words: &str| rows.iter().position(|row| row.contains(words));
        let waits = row("○ w2 waits for w1: Add the tests").unwrap();
        assert!(row("● Fix the two failing screen tests").unwrap() < waits);
        assert_eq!(row("Started w1 for the screen tests."), Some(waits + 1));
    }
}

#[test]
fn a_brief_that_begins_with_the_title_doesnt_say_it_again() {
    let mut home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Down, Code::Right]);
    let shown = |home: &Home| {
        let preview = part.preview("docs", home, &beside(72, 60));
        [draw(&part, home, 76), text(&preview)]
    };
    // The daemon takes the title from the first line, without the signs before it.
    home.missions[2].brief = "## Docs\n\nWrite all of them.".into();
    for shown in shown(&home) {
        assert_eq!(shown.matches("Docs").count(), 1, "{shown}");
        assert_eq!(shown.matches("Write all of them.").count(), 1, "{shown}");
    }
    home.missions[2].brief = "Docs".into();
    for shown in shown(&home) {
        assert_eq!(shown.matches("Docs").count(), 1, "{shown}");
    }
}

#[test]
fn a_tap_in_the_preview_opens_the_chat_or_a_worker() {
    let home = home();
    let mut part = Missions::default();
    let cx = beside(72, 60);
    let lines = part.preview("ship", &home, &cx).into_iter();
    let taps: Vec<_> = lines.filter_map(|line| line.tap).collect();
    let opened: Vec<_> = taps.iter().map(|tap| part.tap(tap, &home, &cx)).collect();
    assert_eq!(opened, [open_session("ship"), open_session("ship-w1")]);
    // The daemon tells what the worker does only while somebody can see it. The other one is
    // closed.
    assert_eq!(part.looks_at("ship", &home), ["ship-w1"]);
    assert!(part.looks_at("missions", &home).is_empty());
}

#[test]
fn a_worker_at_work_moves_nothing_and_leaves_the_log_in_view() {
    let mut home = home();
    let part = Missions::default();
    for workers in 1..=4 {
        for rows in [39, 60, 93] {
            let log = |home: &Home| {
                let lines = part.preview("ship", home, &beside(50, rows));
                let start = |line: &Line| line.text().contains("Started w1");
                lines.iter().position(start).unwrap()
            };
            let quiet = log(&home);
            assert!(
                quiet < usize::from(rows),
                "{workers} workers in {rows} rows"
            );
            for lines in [0, 200] {
                home.recent = vec![ran(lines)];
                assert_eq!(log(&home), quiet);
            }
            home.recent.clear();
        }
        let id = format!("more-{workers}");
        home.sessions.push(session(&id, "More", 0, Role::Worker));
        home.missions[3].workers.push(id);
    }
}

#[test]
fn every_word_of_the_preview_fits() {
    let mut home = home();
    home.missions[3].brief = "Some words and/a/very/long/path/without/a/break. ".repeat(60);
    home.missions[3].log[1].text = "Some words and/a/very/long/path. ".repeat(9);
    home.missions[3].log[1].by = "A mission with a long title".into();
    home.missions[3].waiting = vec!["w2 waits for w1. ".repeat(9)];
    let part = Missions::default();
    for width in [48, 59, 60, 81] {
        let lines = part.preview("ship", &home, &beside(width, 60));
        for line in &lines[1..] {
            let words: usize = line.left.iter().map(Piece::width).sum();
            let cells = usize::from(line.indent) + words;
            assert!(cells <= usize::from(width), "{}", line.text());
        }
    }
}

#[test]
fn a_long_title_is_whole_in_the_preview() {
    let mut home = home();
    home.missions[3].title = "Move billing to its own service without a minute of rest".into();
    let shown = text(&Missions::default().preview("ship", &home, &beside(48, 60)));
    let rows: Vec<_> = shown.lines().take(3).collect();
    assert_eq!(
        rows,
        [
            " ● Move billing to its own service  check in 20m",
            "   without a minute of rest",
            "   /src/vapor   1 worker",
        ]
    );
}

#[test]
fn the_words_of_the_log_stand_in_one_column_on_the_screen() {
    let mut home = home();
    // 11:00am, which is longer than 3:58pm.
    home.missions[3].log[0].at = NOW - 7 * 3_600;
    for width in [48, 72] {
        let lines = Missions::default().preview("ship", &home, &beside(width, 60));
        let stack = Stack {
            parts: vec![(Which::Missions, lines)],
            ..Stack::default()
        };
        let frame = stack.place(100, 60, &mut Scroll::default());
        let words = |words: &str| {
            let mut spots = frame.rows.iter().flat_map(|row| &row.spots);
            let found = spots.find(|spot| match &spot.what {
                What::Words(text, _) => text.as_str().starts_with(words),
                _ => false,
            });
            found.map(|spot| spot.x)
        };
        let first = words("Started w1");
        assert!(first.is_some());
        for others in ["The build", "failed."] {
            assert_eq!(words(others), first, "{others} in {width} cells");
        }
    }
}

#[test]
fn a_report_that_is_the_status_shows_once() {
    let mut home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    for (status, times) in [("Started w1.", 2), ("Started w1  for the screen tests.", 1)] {
        home.missions[3].status = status.into();
        let shown = draw(&part, &home, 76);
        assert_eq!(shown.matches("Started w1").count(), times, "{shown}");
        assert!(shown.contains("The build failed."), "{shown}");
    }
}

#[test]
fn what_agents_write_shows_without_the_signs_of_markdown() {
    let mut home = home();
    let ship = &mut home.missions[3];
    ship.brief = "## Ship it\n\nTake **care**, and read [the plan](docs/plan.md).".into();
    ship.status = "---\n**Merged.** `w1` fixes two tests.".into();
    ship.log[0].text = "Started `w1`.".into();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    let list = text(&part.lines(&home, &cx(76)));
    let preview = text(&part.preview("ship", &home, &beside(72, 60)));
    for words in ["   Merged. w1 fixes two tests.", "  Started w1."] {
        assert!(list.contains(words), "{list}");
        assert!(preview.contains(words), "{preview}");
    }
    for words in ["   Ship it\n", "   Take care, and read the plan.\n"] {
        assert!(preview.contains(words), "{preview}");
    }
}

#[test]
fn the_list_has_the_newest_entries_of_a_log_and_the_preview_has_all() {
    let mut home = home();
    let entry = |n| LogLine {
        at: NOW - n,
        kind: LogKind::Message,
        by: "Manager".into(),
        text: format!("Entry {n}."),
    };
    home.missions[3].log = (0..9).map(entry).collect();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    let entries = |lines: &[Line]| text(lines).matches("Entry").count();
    assert_eq!(entries(&part.lines(&home, &cx(76))), NEWEST);
    assert_eq!(entries(&part.preview("ship", &home, &beside(72, 60))), 9);
}

#[test]
fn a_phone_shows_the_state_or_the_next_check() {
    let mut home = home();
    let mut part = Missions::default();
    part.tap(&Tap("count".into()), &home, &cx(38));
    let shown = draw(&part, &home, 38);
    assert!(shown.contains("Ship 0.8  1 worker\n"), "{shown}");
    assert!(shown.contains("Docs  check Thu 10am\n"), "{shown}");
    let mut waits = |minutes: Secs| {
        let until = Some(NOW + minutes * 60);
        home.missions[2].state = MissionState::WaitingForUsage { until };
        [draw(&part, &home, 38), draw(&part, &home, 76)]
    };
    let [phone, roomy] = waits(40 * 60);
    assert!(phone.contains("◇ Docs  until Thu 10am\n"), "{phone}");
    assert!(roomy.contains("no usage until Thu 10am\n"), "{roomy}");
    let [phone, roomy] = waits(44);
    assert!(phone.contains("◇ Docs  for 44m\n"), "{phone}");
    assert!(roomy.contains("no usage for 44m\n"), "{roomy}");
}

// [missions.chat]
#[test]
fn actions_name_the_mission_and_change_with_its_state() {
    let mut home = home();
    let mut part = Missions::default();
    let set = |did: Did| match did {
        Did::And(Then::Ask(HomeRequest::Mission { id, act })) => (id, act),
        other => panic!("{other:?}"),
    };
    let did = press(
        &mut part,
        &home,
        &[Code::Enter, Code::Right, Code::Right, Code::Enter],
    );
    assert_eq!(set(did), ("ship".into(), MissionAct::Pause));
    home.missions[3].state = MissionState::Paused;
    part.changed(&home, &cx(76));
    let did = press(&mut part, &home, &[Code::Enter]);
    assert_eq!(set(did), ("ship".into(), MissionAct::Resume));
    let did = press(&mut part, &home, &[Code::Right, Code::Right, Code::Enter]);
    assert_eq!(set(did), ("ship".into(), MissionAct::Archive));

    // Archiving moves it under the fold, and the highlight stays in the list.
    home.missions[3].state = MissionState::Archived;
    part.changed(&home, &cx(76));
    let shown = draw(&part, &home, 76);
    assert!(shown.contains("\n>"), "{shown}");
    let did = press(
        &mut part,
        &home,
        &[
            Code::End,
            Code::Enter,
            Code::Down,
            Code::Right,
            Code::Right,
            Code::Enter,
        ],
    );
    assert_eq!(set(did), ("ship".into(), MissionAct::Reopen));
}

#[test]
fn a_tap_shows_more_and_a_second_tap_opens_the_chat() {
    let home = home();
    let mut part = Missions::default();
    part.tap(&Tap("count".into()), &home, &cx(38));
    let row = Tap("mission docs".into());
    assert_eq!(part.tap(&row, &home, &cx(38)), Did::Done);
    assert!(draw(&part, &home, 38).contains(" Pause "));
    let Did::And(Then::Ask(HomeRequest::Open { session, .. })) = part.tap(&row, &home, &cx(38))
    else {
        panic!("the second tap opens it");
    };
    assert_eq!(session, "docs");
}

#[test]
fn letters_go_to_the_prompt_and_esc_closes_the_list() {
    let home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter]);
    assert_eq!(press(&mut part, &home, &[Code::Char('p')]), Did::Pass);
    assert_eq!(press(&mut part, &home, &[Code::Up]), Did::Pass);
    assert_eq!(press(&mut part, &home, &[Code::Esc]), Did::Done);
    assert!(!part.open());
    assert_eq!(press(&mut part, &home, &[Code::Esc]), Did::Pass);
}

// [missions.list]
#[test]
fn the_last_archived_mission_stays_within_reach_for_seven_days() {
    for width in [40, 60, 80] {
        let mut home = home();
        home.missions.truncate(1);
        let mut part = Missions::default();
        let mut cx = tall(width, 10);
        home.missions[0].updated = NOW - 7 * 86_400 + 1;
        let lines = part.lines(&home, &cx);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].left, [Piece::new(Tone::Dim, "1 mission archived")]);
        let tap = lines[0].tap.as_ref().unwrap();
        assert_eq!(part.tap(tap, &home, &cx), Did::Done);
        assert!(part.open());
        assert!(text(&part.lines(&home, &cx)).contains("Last year"));
        assert_eq!(
            part.key(Key::plain(Code::Enter), &home, &cx),
            open_session("gone")
        );
        part.key(Key::plain(Code::Esc), &home, &cx);
        part.key(Key::plain(Code::Enter), &home, &cx);
        assert!(part.open());
        cx.now += 1;
        part.changed(&home, &cx);
        assert!(!part.open());
        assert!(part.lines(&home, &cx).is_empty());
        assert_eq!(part.key(Key::plain(Code::Enter), &home, &cx), Did::Pass);
    }
}

#[test]
fn archiving_the_last_mission_keeps_the_list_open() {
    let mut home = home();
    home.missions.retain(|m| m.id == "ship");
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter]);
    home.missions[0].state = MissionState::Archived;
    part.changed(&home, &cx(76));
    assert!(part.open());
    assert_eq!(part.chosen(), Some("ship"));
    assert!(draw(&part, &home, 76).contains("Ship 0.8"));
    assert_eq!(
        press(&mut part, &home, &[Code::Right, Code::Right, Code::Enter]),
        Did::And(Then::Ask(HomeRequest::Mission {
            id: "ship".into(),
            act: MissionAct::Reopen
        }))
    );
}

proptest! {
    // Whatever the person presses while missions come and go, one row has the highlight.
    #[test]
    fn one_row_always_has_the_highlight(
        steps in proptest::collection::vec((0usize..15, 0usize..4, 0usize..7), 1..60),
    ) {
        let mut home = home();
        let mut part = Missions::default();
        let mut cx = cx(76);
        for (step, which, state) in steps {
            let code = match step {
                0 => Code::Enter,
                1 => Code::Left,
                2 | 3 => Code::Right,
                4 => Code::Up,
                5 | 6 => Code::Down,
                7 => Code::Home,
                8 => Code::End,
                9 => Code::PageDown,
                10 => Code::Esc,
                11 => {
                    home.missions[which].state = [
                        MissionState::Working,
                        MissionState::NeedsYou,
                        MissionState::WaitingForUsage { until: Some(NOW + 60) },
                        MissionState::Done,
                        MissionState::Resting,
                        MissionState::Paused,
                        MissionState::Archived,
                    ][state];
                    part.changed(&home, &cx);
                    continue;
                }
                12 => {
                    let state = if home.sessions[2].state == SessionState::Closed {
                        SessionState::Working
                    } else {
                        SessionState::Closed
                    };
                    home.sessions[2].state = state;
                    part.changed(&home, &cx);
                    continue;
                }
                // The pane gets another size.
                13 => {
                    cx.room = [None, Some(9), Some(40)][which % 3];
                    let marked = part.lines(&home, &cx).iter().filter(|l| l.marked).count();
                    prop_assert_eq!(marked, usize::from(count(&home, cx.now).is_some()));
                    continue;
                }
                _ => {
                    part.tap(&Tap(format!("mission {}", home.missions[which].id)), &home, &cx);
                    continue;
                }
            };
            part.key(Key::plain(code), &home, &cx);
            let lines = part.lines(&home, &cx);
            let marked = lines.iter().filter(|l| l.marked).count();
            prop_assert_eq!(marked, usize::from(!lines.is_empty()));
        }
    }
}
