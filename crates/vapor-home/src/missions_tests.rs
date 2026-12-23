// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use vapor_proto::home::{Client, Effort, Family, Group, LogKind, LogLine, Role};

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
        place: match role {
            Role::Chat => Place::Rex {
                group: "missions".into(),
                tab: id.into(),
                order,
            },
            Role::Worker => Place::Detached {
                group: "missions".into(),
            },
        },
        started: NOW - 900,
        updated: NOW - 120,
        summary: String::new(),
        mission: None,
        role: Some(role),
        login: None,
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
        log: Vec::new(),
        updated: NOW - 3 * 86_400,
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
            by: "manager".into(),
            text: "Started w1 for the screen tests.".into(),
        },
        LogLine {
            at: NOW - 7_300,
            kind: LogKind::Problem,
            by: "w0".into(),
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

fn draw(part: &Missions, home: &Home, width: u16) -> String {
    let lines = part.lines(home, &cx(width));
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

>● Ship 0.8  1 worker  check in 20m
   The parser is merged. One worker is fixing two screen tests.
 ○ Docs  check Thu 10am
   Ship the new version.
 ○ Another  paused
   Ship the new version.

 Archived  1"
    );
}

#[test]
fn right_shows_workers_the_log_and_what_can_be_done() {
    let home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter, Code::Right]);
    let shown = draw(&part, &home, 76);
    let ship: Vec<_> = shown.lines().skip(2).take(8).collect();
    assert_eq!(
        ship,
        [
            ">● Ship 0.8  1 worker  check in 20m",
            "   The parser is merged. One worker is fixing two screen tests.",
            "   ● Fix the two failing screen tests  Sol high  2m",
            "   4m   manager   Started w1 for the screen tests.",
            "   2h   w0        The build failed.",
            "    Open    Pause    Archive",
            "",
            " ○ Docs  check Thu 10am",
        ]
    );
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
fn a_phone_shows_the_state_or_the_next_check() {
    let mut home = home();
    let mut part = Missions::default();
    part.tap(&Tap("count".into()), &home, &cx(38));
    let shown = draw(&part, &home, 38);
    assert!(shown.contains("Ship 0.8  1 worker\n"), "{shown}");
    assert!(shown.contains("Docs  check Thu 10am\n"), "{shown}");
    let until = Some(NOW + 40 * 3_600);
    home.missions[2].state = MissionState::WaitingForUsage { until };
    let shown = draw(&part, &home, 38);
    assert!(shown.contains("◇ Docs  until Thu 10am\n"), "{shown}");
}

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

#[test]
fn the_row_is_gone_when_every_mission_is_archived() {
    let mut home = home();
    let mut part = Missions::default();
    press(&mut part, &home, &[Code::Enter]);
    home.missions.truncate(1);
    part.changed(&home, &cx(76));
    assert!(!part.open());
    assert_eq!(part.lines(&home, &cx(76)), []);
}

proptest! {
    // Whatever the person presses while missions come and go, one row has the highlight.
    #[test]
    fn one_row_always_has_the_highlight(
        steps in proptest::collection::vec((0usize..14, 0usize..4, 0usize..7), 1..60),
    ) {
        let mut home = home();
        let mut part = Missions::default();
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
                    part.changed(&home, &cx(76));
                    continue;
                }
                12 => {
                    let state = if home.sessions[2].state == SessionState::Closed {
                        SessionState::Working
                    } else {
                        SessionState::Closed
                    };
                    home.sessions[2].state = state;
                    part.changed(&home, &cx(76));
                    continue;
                }
                _ => {
                    part.tap(&Tap(format!("mission {}", home.missions[which].id)), &home, &cx(38));
                    continue;
                }
            };
            part.key(Key::plain(code), &home, &cx(76));
            let lines = part.lines(&home, &cx(76));
            let marked = lines.iter().filter(|l| l.marked).count();
            prop_assert_eq!(marked, usize::from(!lines.is_empty()));
        }
    }
}
