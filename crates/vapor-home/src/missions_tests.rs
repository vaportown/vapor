// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::layout::{Scroll, Stack, What};
use crate::view::Which;
use proptest::prelude::*;
use vapor_proto::home::{
    Client, Effort, Family, Gap, Group, LineKind, LogKind, LogLine, MissionFuel, Moment,
    MomentKind, MomentLine, NeedKind, Place, Recent, Role,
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
        pictures: false,
        room: None,
        tall: false,
        foot: true,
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
        turn_end: None,
        summary_at: None,
        uses_current_settings: false,
        archive_revision: None,
        ultra: false,
        repository: None,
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
        findings: Vec::new(),
        log: Vec::new(),
        updated: NOW - 3 * 86_400,
        code: String::new(),
        fuel: None,
        limit: None,
        models: Vec::new(),
        every: None,
        checks: None,
        auto_stop: None,
        failed: false,
        summary: Default::default(),
        report_pause: None,
    }
}

fn fuel(week: u32, all: u32) -> Option<MissionFuel> {
    Some(MissionFuel {
        week,
        all,
        ..MissionFuel::default()
    })
}

/// Two active missions, a paused one that nobody counted yet, and an archived one.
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
    ship.code = "vap".into();
    ship.fuel = fuel(118, 12_690);
    let mut docs = mission("docs", "Docs", MissionState::Resting);
    docs.next_check = Some(NOW + 40 * 3_600);
    docs.code = "hlp".into();
    docs.folder = "/src/help".into();
    docs.fuel = fuel(46, 46);
    docs.every = Some(3 * 86_400);
    docs.models = vec![Family::Opus, Family::Sol];
    let mut old = mission("old", "Another", MissionState::Paused);
    old.code = "vap".into();
    home.missions = vec![
        mission("gone", "Last year", MissionState::Archived),
        old,
        docs,
        ship,
    ];
    home
}

/// This many missions that wait for their next check, one hour after the other.
fn many(count: usize) -> Home {
    let mut home = Home::empty();
    let one = |n: usize| {
        let mut one = mission(
            &format!("m{n}"),
            &format!("Mission {n}"),
            MissionState::Resting,
        );
        one.next_check = Some(NOW + (n as u64 + 1) * 3_600);
        one
    };
    home.missions = (0..count).map(one).collect();
    home
}

/// A pane with this many rows for the missions while their list is closed.
fn tall(width: u16, rows: u16) -> Cx {
    Cx {
        room: Some(rows),
        ..cx(width)
    }
}

/// The rows in a pane that has room for all of them.
fn draw(part: &Missions, home: &Home, width: u16) -> String {
    text(&part.lines(home, &tall(width, 40)))
}

/// The heading, where the words have this many cells.
fn heading(home: &Home, width: u16) -> String {
    let head = Missions::default().head(home, &cx(width));
    let rows = head.map(|head| head.rows(width, false, true));
    rows.map(|rows| rows[0].text()).unwrap_or_default()
}

fn foot(part: &Missions, home: &Home, width: u16) -> String {
    let foot = part.foot(home, &tall(width, 5));
    let line = fit::line(foot.left, foot.right, width);
    line.text().trim_start().to_owned()
}

fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let mark = if line.marked { ">" } else { " " };
        let text = format!("{mark}{}{}", " ".repeat(line.indent.into()), line.text());
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn press_in(part: &mut Missions, home: &Home, cx: &Cx, codes: &[Code]) -> Did {
    let mut did = Did::Done;
    for code in codes {
        did = part.key(Key::plain(*code), home, cx);
    }
    did
}

/// In a pane with one row for each mission.
fn press(part: &mut Missions, home: &Home, codes: &[Code]) -> Did {
    press_in(part, home, &tall(76, 5), codes)
}

/// The key of the row with the highlight. The loop gives it to the heading when there is none.
fn at(part: &Missions, home: &Home, cx: &Cx) -> String {
    let lines = part.lines(home, cx).into_iter();
    let marked: Vec<_> = lines
        .filter(|line| line.marked)
        .map(|line| line.key)
        .collect();
    marked.join(" ")
}

/// The highlight comes from above, as from the sessions.
fn entered(home: &Home, cx: &Cx) -> Missions {
    let mut part = Missions::default();
    part.enter(From::Above, home, cx);
    part
}

fn asks(did: Did) -> (String, MissionAct) {
    match did {
        Did::And(Then::Ask(HomeRequest::Mission { id, act })) => (id, act),
        other => panic!("{other:?}"),
    }
}

// [missions.list] [missions.stop] A question on a paused mission also needs an answer.
#[test]
fn compact_mission_cards_lead_with_the_open_question() {
    let mut home = home();
    let mut need = crate::sample::busy().needs.remove(0);
    need.kind = NeedKind::Question;
    need.text = "Publish the package?".into();
    need.mission = Some("ship".into());
    home.needs = vec![need];
    home.missions[3].status = "The build passed.".into();
    for state in [MissionState::NeedsYou, MissionState::Paused] {
        home.missions[3].state = state;
        let m = &home.missions[3];
        let draw = |rows| {
            text(&card(
                m,
                &home,
                &Cx {
                    rows,
                    tiles: true,
                    ..cx(60)
                },
            ))
        };
        assert!(draw(2).contains("Publish the package?"));
        assert!(draw(4).contains("The build passed."));
    }
    home.needs.clear();
    let lines = card(&home.missions[3], &home, &cx(60));
    assert!(text(&lines).contains("The build passed."));
}

// [missions.list] [queue.changed] Show the decision in the same place as its context.
#[test]
fn mission_detail_opens_with_the_current_report_and_its_request() {
    let mut home = home();
    let m = &mut home.missions[3];
    m.status = "**Linux passed.** The Mac build needs review.".into();
    m.brief = "Run all checks and collect the results.".into();
    m.state = MissionState::NeedsYou;
    m.summary.scalable = Some(Scaling::Offered {
        count: 1,
        by: ScaleBy::Earlier,
        until: NOW + 300,
    });
    home.settings.rows.clear();
    let mut need = crate::sample::busy().needs.remove(0);
    need.kind = NeedKind::Question;
    need.text = "Retry the build?".into();
    need.mission = Some(m.id.clone());
    home.needs = vec![need];
    for width in [34, 40, 60, 80] {
        let pane = Cx {
            tiles: true,
            ..cx(width)
        };
        let mut part = Missions::default();
        part.tap(&Tap("mission ship".into()), &home, &pane);
        let rows = part.preview("ship", &home, &pane);
        let initial = text(&rows[..rows.len().min(7)]);
        assert!(
            initial.contains("Linux passed.") && initial.contains("Retry the build?"),
            "{width}\n{initial}"
        );
        assert!(initial.contains("Review request"), "{width}\n{initial}");
        let all = text(&rows);
        assert_eq!(all.matches("Linux passed.").count(), 1);
        let forecast = all.find("no setting").unwrap();
        assert!(all.find("Review request").unwrap() < forecast, "{all}");
        assert!(all.find("Linux passed.").unwrap() < forecast, "{all}");
        assert!(all.contains("Run all checks"));
        assert!(all.contains("Open chat") && all.contains("Pause"));
        let action = rows
            .iter()
            .flat_map(|line| line.left.iter().chain(&line.right))
            .find_map(|p| match p {
                Piece::Text { text, tap, .. } if text.contains("Review request") => tap.clone(),
                _ => None,
            })
            .unwrap();
        let mut changed = home.clone();
        changed.needs[0].seen.push_str("-again");
        assert!(matches!(part.tap(&action, &changed, &pane), Did::Done));
        assert!(
            matches!(part.tap(&action, &home, &pane), Did::And(Then::Tap(Which::Queue, t)) if t == queue::item(&home.needs[0]))
        );
        assert!(part.inspected().is_none());
    }
}

// [missions.list] [missions.fuel] [screen.tap] [screen.widths]
#[test]
fn mission_cards_use_two_title_and_two_summary_lines_before_clipping() {
    let mut home = home();
    let m = &mut home.missions[3];
    m.title = "Review the release notes for the new upload worker".into();
    m.status = "Two new cases pass. The nightly test needs one more run.".into();
    m.next_check = None;
    let m = &home.missions[3];
    for width in [40, 60, 80] {
        let pane = Cx {
            rows: 4,
            tiles: true,
            ..cx(width)
        };
        let rows = Missions::default().tile("ship", &home, &pane);
        let shown = text(&rows);
        let words = rows
            .iter()
            .map(|line| Line::new("", line.left.clone()).text())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            words.contains(&m.title) && words.contains(&m.status),
            "{shown}"
        );
        assert!(
            shown.contains("vapor") && shown.contains("working"),
            "{shown}"
        );
        assert!(!shown.contains("118") && !shown.contains('%'), "{shown}");
        if width == 40 {
            assert_eq!(rows.len(), 4);
            assert_eq!(rows[1].join, Join::Space);
            assert_eq!(rows[3].join, Join::Space);
            assert!(rows[1].text().contains("vapor"));
        }
        for row in rows {
            assert_eq!(row.tap.as_ref().unwrap().0, "mission ship");
            let cells = row
                .left
                .iter()
                .chain(&row.right)
                .map(Piece::width)
                .sum::<usize>();
            let gap = 2 * usize::from(!row.left.is_empty() && !row.right.is_empty());
            assert!(
                usize::from(row.indent) + cells + gap <= width.into(),
                "{shown}"
            );
        }
    }
}

// [missions.reserve] A mission can keep its offer while a change in
// regular use, the setting or the age of the forecast prevents a start.
#[test]
fn a_mission_explains_why_its_offer_might_wait() {
    use vapor_proto::home::Outlook;
    use vapor_proto::settings::{Row, Setting};
    let mut m = mission("study", "Study", MissionState::Resting);
    let mut home = home();
    home.settings.rows.clear();
    home.settings.confirmed = true;
    m.summary.scalable = Some(Scaling::Offered {
        count: 1,
        by: ScaleBy::Earlier,
        until: NOW + 600,
    });
    let show = |home: &Home, now| {
        text(&status_lines(&m, "", Some(home), 44, now))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert!(show(&home, NOW).contains("no setting"));
    home.settings.rows.push(Row {
        setting: Setting::MissionScaling,
        on: true,
        note: None,
        fixed: None,
    });
    let reset = NOW + 86_400;
    for (outlook, phrase) in [
        (
            Outlook::Spare {
                percent: 23,
                expires: reset,
                several: true,
            },
            "23% of the weekly quota",
        ),
        (
            Outlook::Spare {
                percent: 23,
                expires: NOW,
                several: false,
            },
            "current usage forecast",
        ),
        (Outlook::OnPace { resets: reset }, "Regular work"),
        (
            Outlook::Depleted {
                at: NOW,
                resets: Some(reset),
                to_claim: 1,
            },
            "Regular work",
        ),
        (Outlook::Stale { read: NOW - 600 }, "current usage forecast"),
        (Outlook::NoneUsable, "available subscription login"),
    ] {
        home.usage.outlook = outlook;
        let shown = show(&home, NOW);
        assert!(
            shown.contains(phrase) && shown.contains("earlier pass"),
            "{shown}"
        );
        assert!(!show(&home, NOW + 600).contains(phrase));
    }
    home.settings.confirmed = false;
    assert!(show(&home, NOW).contains("Review Settings"));
    home.settings.rows[0].on = false;
    assert!(show(&home, NOW).contains("Scale missions is off"));
}

// [missions.reserve] [missions.list]
#[test]
fn identify_extra_work_without_displacing_the_state_or_promising_a_start() {
    let mut row = mission("study", "Study", MissionState::Working);
    let home = home();
    for (scalable, note) in [
        (
            Scaling::Possible { parallel: true },
            "another worker or an earlier pass",
        ),
        (
            Scaling::Possible { parallel: false },
            "propose an earlier pass",
        ),
        (
            Scaling::Offered {
                count: 1,
                by: ScaleBy::Parallel,
                until: NOW + 59,
            },
            "proposed another worker",
        ),
        (
            Scaling::Offered {
                count: 1,
                by: ScaleBy::Earlier,
                until: NOW + 7200,
            },
            "expires in 2h",
        ),
        (
            Scaling::Working {
                running: 1,
                offered: 0,
                until: None,
                by: ScaleBy::Earlier,
                worker: 31,
            },
            "w31",
        ),
    ] {
        row.summary.scalable = Some(scalable);
        let progress = progress_lines(&row.summary, NOW).join(" ");
        assert!(
            progress.contains("Scalable") && progress.contains(note),
            "{progress}"
        );
        for width in 27..=140 {
            let p = cx(width);
            for line in [titled(&row, &home, &p), table(&[&row], &home, &p).remove(0)] {
                let words = line.text();
                assert!(words.contains("working"), "{width} {words}");
                if width >= 80 {
                    assert!(words.contains("scalable"), "{words}");
                }
            }
        }
    }
    row.summary.scalable = Some(Scaling::Offered {
        count: 1,
        by: ScaleBy::Earlier,
        until: NOW,
    });
    assert!(progress_lines(&row.summary, NOW).is_empty());
    assert!(!titled(&row, &home, &cx(80)).text().contains("scalable"));
}

// [missions.list]
#[test]
fn the_client_mark_describes_all_open_workers_or_the_chat_when_alone() {
    let mut home = home();
    let pane = Cx {
        tiles: true,
        pictures: true,
        rows: 4,
        ..cx(60)
    };
    let show = |home: &Home| text(&Missions::default().tile("ship", home, &pane));
    assert!(show(&home).contains("(Codex)"));
    home.missions[3].workers.push("other".into());
    let mut other = session("other", "Check spelling", 2, Role::Worker);
    other.client = Client::Claude;
    home.sessions.push(other);
    let words = show(&home);
    assert!(
        !words.contains("(Codex)") && !words.contains("(Claude)"),
        "{words}"
    );
    home.sessions.last_mut().unwrap().state = SessionState::Closed;
    assert!(show(&home).contains("(Codex)"));
    home.missions[3].workers.clear();
    home.sessions[1].client = Client::Claude;
    assert!(show(&home).contains("(Claude)"));
    home.missions[3].chat = None;
    assert!(!show(&home).contains("(Claude)"));
}

// [missions.list]
#[test]
fn a_row_says_where_it_works_and_what_it_does() {
    let home = home();
    let one = |width| text(&Missions::default().lines(&home, &tall(width, 3)));
    for width in [76, 48, 27] {
        assert_eq!(
            one(width),
            " ● Ship 0.8  vap    working
 ○ Docs      hlp    Thu 10a
 ○ Another   vap     paused"
        );
    }
    assert_eq!(
        one(22),
        " ● Ship 0.8    working
 ○ Docs    Thu 10a
 ○ Another     paused"
    );
}

// [missions.list]
#[test]
fn each_mission_has_two_rows_where_all_of_them_can_have_two() {
    let mut home = home();
    let shown = |home: &Home, cx: &Cx| text(&Missions::default().lines(home, cx));
    // Until the manager has said something, the brief begins there.
    let two = shown(&home, &tall(48, 6));
    assert_eq!(two.lines().count(), 6);
    assert!(
        two.starts_with(" ● Ship 0.8  working\n   vap · The parser is merged. One worker is"),
        "{two}"
    );
    assert!(
        two.contains(" ○ Docs  Thu 10a\n   hlp · Ship the new version."),
        "{two}"
    );
    assert_eq!(shown(&home, &tall(48, 30)), two);
    assert_eq!(shown(&home, &tall(48, 5)).lines().count(), 3);
    let wide = shown(&home, &tall(76, 6));
    assert!(wide.contains(&home.missions[3].status), "{wide}");
    // On a phone the details control remains available beside the summary.
    let phone = shown(&home, &tall(33, 6));
    assert!(
        phone.contains("vap · The parser") && phone.matches("More ▾").count() == 3,
        "{phone}"
    );
    // A reading on a paused mission does not move its text.
    home.missions[1].fuel = fuel(9, 9);
    assert_eq!(shown(&home, &tall(48, 6)), two);
    // An earlier daemon knows no code and no number.
    for mission in &mut home.missions {
        (mission.code, mission.fuel) = (String::new(), None);
    }
    let words = shown(&home, &tall(48, 6));
    assert!(
        words.starts_with(" ● Ship 0.8  working\n   The parser"),
        "{words}"
    );
}

#[test]
fn a_title_is_whole_before_the_state_beside_it_is() {
    let mut home = home();
    home.missions[2].title = "Translate the help pages into nine languages".into();
    home.missions[2].state = MissionState::WaitingForUsage {
        until: Some(NOW + 40 * 3_600),
    };
    let row = |width| {
        let words = Missions::default().lines(&home, &tall(width, 6))[2].text();
        words.split_once(' ').unwrap().1.to_owned()
    };
    let title = "Translate the help pages into nine languages";
    assert_eq!(row(67), format!("{title}  waits until Thu 10a"));
    assert_eq!(row(66), format!("{title}  until Thu 10a"));
    assert_eq!(row(60), format!("{title}  Thu 10a"));
    assert_eq!(row(57), format!("{title}  Thu 10a"));
    assert_eq!(row(48), "Translate the help pages into nine l…  Thu 10a");

    // It has every cell that these words leave.
    let mut home = many(1);
    home.missions[0].title = "Keep the test suite green".into();
    home.missions[0].next_check = Some(NOW + 73 * 60);
    let row = |width| Missions::default().lines(&home, &tall(width, 2))[0].text();
    assert_eq!(row(34), "○ Keep the test suite green  7:13p");
    assert_eq!(row(33), "○ Keep the test suite gre…  7:13p");
}

/// Right shows more of one mission, and no other row moves or comes for that.
#[test]
fn the_details_leave_the_other_rows_as_they_are() {
    for (home, rows) in [(home(), 3), (home(), 6), (many(30), 4)] {
        let cx = tall(48, rows);
        let mut part = entered(&home, &cx);
        press_in(&mut part, &home, &cx, &[Code::Down]);
        let before = part.lines(&home, &cx);
        press_in(&mut part, &home, &cx, &[Code::Right]);
        let after = part.lines(&home, &cx);
        assert!(after.len() > before.len() && part.open());
        let others = |lines: &[Line]| {
            let at = at(&part, &home, &cx);
            let lines = lines.iter().filter(|line| line.key != at);
            lines.map(Line::text).collect::<Vec<_>>()
        };
        assert_eq!(others(&after), others(&before));
        // Down goes on to the next row, as it does without the details.
        press_in(&mut part, &home, &cx, &[Code::Down]);
        assert!(!part.open());
    }
    // Where nobody says how many rows there are, all of them show.
    let home = many(30);
    let mut part = entered(&home, &tall(48, 4));
    press_in(&mut part, &home, &tall(48, 4), &[Code::Right]);
    let shown = part.lines(&home, &cx(48));
    assert!(shown.iter().any(|line| line.key == "m29"));
}

#[test]
fn the_details_expand_the_summary_under_the_project() {
    let mut home = home();
    let cx = tall(48, 6);
    let mut part = entered(&home, &cx);
    let before = text(&part.lines(&home, &cx));
    press_in(&mut part, &home, &cx, &[Code::Right]);
    let shown = text(&part.lines(&home, &cx));
    let start = ">● Ship 0.8  working
   vap
   The parser is merged. One worker is fixing two
   screen tests.
   Ship the new version.
";
    assert!(shown.starts_with(start), "{shown}");
    press_in(&mut part, &home, &cx, &[Code::Left]);
    assert_eq!(text(&part.lines(&home, &cx)), before);
    // Nobody knows the code or the number, so no row stands empty.
    press_in(&mut part, &home, &cx, &[Code::Right]);
    (home.missions[3].code, home.missions[3].fuel) = (String::new(), None);
    let shown = text(&part.lines(&home, &cx));
    let start = ">● Ship 0.8  working\n   The parser is merged.";
    assert!(shown.starts_with(start), "{shown}");
}

/// It gets the rows of all the other parts when it needs them.
#[test]
fn an_open_list_has_two_rows_for_each_where_they_fit() {
    let home = home();
    let mut cx = Cx { rows: 6, ..cx(48) };
    let mut part = Missions::default();
    part.unfold(&home, &cx);
    let rows = |part: &Missions, cx: &Cx| part.lines(&home, cx).len();
    // The archived ones have a heading, and one row each.
    assert_eq!(rows(&part, &cx), 6 + 1);
    part.archived = true;
    assert_eq!(rows(&part, &cx), 6 + 2);
    cx.rows = 5;
    assert_eq!(rows(&part, &cx), 3 + 2);
    // The closed list has less room than that.
    (cx.room, cx.rows) = (Some(3), 6);
    assert_eq!(rows(&part, &cx), 6 + 2);
    assert_eq!(rows(&Missions::default(), &cx), 3);
    // A page is as many missions as fit on one.
    let home = many(30);
    for (room, page) in [(30, 10), (60, 5)] {
        let cx = Cx {
            rows: 10,
            ..tall(48, room)
        };
        let mut part = entered(&home, &cx);
        part.open = true;
        press_in(&mut part, &home, &cx, &[Code::PageDown]);
        assert_eq!(at(&part, &home, &cx), format!("m{page}"));
    }
}

// [missions.list]
#[test]
fn what_needs_the_person_comes_first_then_what_works_then_the_soonest_check() {
    let mut home = many(7);
    let hour = 3_600;
    let states = [
        (MissionState::Paused, None),
        (MissionState::Resting, Some(NOW + 9 * hour)),
        (MissionState::Done, Some(NOW + 2 * hour)),
        (
            MissionState::WaitingForUsage {
                until: Some(NOW + 5 * hour),
            },
            Some(NOW + hour),
        ),
        (MissionState::Working, Some(NOW + hour)),
        (MissionState::Archived, None),
        (MissionState::NeedsYou, Some(NOW + 20 * hour)),
    ];
    for (mission, (state, next)) in home.missions.iter_mut().zip(states) {
        (mission.state, mission.next_check) = (state, next);
    }
    let order = |home: &Home| {
        let lines = Missions::default().lines(home, &tall(76, 9)).into_iter();
        lines.map(|line| line.key).collect::<Vec<_>>()
    };
    assert_eq!(order(&home), ["m6", "m4", "m2", "m3", "m1", "m0"]);
    // Two that say the same always stand in the same order.
    for mission in &mut home.missions {
        (mission.state, mission.next_check) = (MissionState::Resting, None);
        mission.title = "The same".into();
    }
    let first = order(&home);
    home.missions.reverse();
    assert_eq!(order(&home), first);
}

#[test]
fn the_highlight_stays_on_its_mission_when_the_order_changes() {
    let mut home = home();
    let cx = tall(76, 3);
    let mut part = entered(&home, &cx);
    assert_eq!(at(&part, &home, &cx), "ship");
    press(&mut part, &home, &[Code::Down]);
    assert_eq!(at(&part, &home, &cx), "docs");
    home.missions[2].state = MissionState::NeedsYou;
    part.changed(&home, &cx);
    let first = &part.lines(&home, &cx)[0];
    assert!(first.marked && first.text().contains("Docs"));
    assert_eq!(
        press(&mut part, &home, &[Code::Enter, Code::Enter]),
        open_session("docs")
    );
    assert_eq!(press(&mut part, &home, &[Code::Up, Code::Up]), Did::Pass);
}

// [missions.list] [missions.fuel]
#[test]
fn fuel_amounts_stay_in_details_for_every_list_size() {
    let mut home = home();
    let part = Missions::default();
    let partial = Some(MissionFuel {
        gap: Some(Gap::Week),
        ..MissionFuel::default()
    });
    for reading in [None, partial, fuel(0, 9), fuel(400_000, 700_000)] {
        home.missions[1].fuel = reading;
        for width in [34, 40, 60, 80, 108] {
            for rows in [3, 6, 12] {
                let pane = tall(width, rows);
                let lines = part.lines(&home, &pane);
                let words = text(&lines);
                assert!(
                    words.contains("working") && words.contains("paused"),
                    "{words}"
                );
                assert!(
                    !words.contains("fuel") && !words.contains("118") && !words.contains("400k"),
                    "{words}"
                );
                assert!(
                    lines
                        .iter()
                        .flat_map(|l| l.left.iter().chain(&l.right))
                        .all(|piece| !matches!(piece, Piece::Bar { .. }))
                );
            }
        }
    }
    let shown = text(&facts(&home.missions[3], &home.fuel, 80, &cx(80)));
    assert!(
        shown.contains("118 fuel") && shown.contains("12,690 in all"),
        "{shown}"
    );
}

// [missions.fuel] [screen.widths]
#[test]
fn mission_details_show_the_last_seven_days_and_their_events() {
    use vapor_proto::home::{FuelEvent, FuelHistory};
    use vapor_proto::work::Subject;
    let mut home = home();
    let part = Missions::default();
    let mission = &home.missions[3];
    let start = NOW - 6 * 86_400 - 18 * 3600;
    home.fuel.push(FuelHistory {
        subject: Subject::Mission(mission.id.clone()),
        start,
        step: 86_400,
        microfuel: vec![0, 2_000_000, 0, 50_000_000, 60_000_000, 0, 6_000_000],
        partial: false,
        events: vec![(start + 1, FuelEvent::Switched), (NOW, FuelEvent::NeedsYou)],
    });
    for width in [34, 40, 60, 80, 108] {
        let shown = text(&part.details(mission, &home, &cx(width)));
        for word in ["118 fuel", "Wed", "Tue", "Switched", "Needs you", "█"] {
            assert!(shown.contains(word), "{width}: {word}\n{shown}");
        }
    }
}

#[test]
fn fuel_in_details_has_all_its_digits() {
    for (n, whole) in [
        (0, "0"),
        (999, "999"),
        (1_000, "1,000"),
        (12_690, "12,690"),
        (1_250_000, "1,250,000"),
        (999_999_999, "999,999,999"),
    ] {
        assert_eq!(exact(n), whole);
    }
}

// [missions.list]
#[test]
fn a_limit_shows_from_eighty_percent_on() {
    let mut home = home();
    home.missions[3].limit = Some(1_000);
    let mut row = |used, width| {
        home.missions[3].fuel = fuel(used, used);
        let line = Missions::default().lines(&home, &tall(width, 3)).remove(0);
        let warm = line.left.iter().chain(&line.right);
        let warm = warm
            .filter(|piece| matches!(piece, Piece::Text { tone, .. } if *tone == Tone::Caution));
        (line.text(), warm.count())
    };
    for width in [76, 48, 34] {
        let (words, warm) = row(799, width);
        assert!(words.ends_with(" working") && warm == 0, "{words}");
    }
    let (words, warm) = row(800, 76);
    assert!(words.ends_with(" 80% of its limit") && warm == 1, "{words}");
    assert!(row(1_000, 76).0.ends_with(" 100% of its limit"));
    assert!(row(925, 48).0.ends_with(" 92% of its limit"));
    assert!(row(925, 30).0.ends_with(" 92% limit"));
    assert!(row(123_456, 30).0.ends_with(" 999% limit"));
    // What waits, needs the person, or is paused says that first.
    let until = Some(NOW + 40 * 3_600);
    for (state, says) in [
        (MissionState::NeedsYou, "needs you"),
        (
            MissionState::WaitingForUsage { until },
            "waits until Thu 10a",
        ),
        (
            MissionState::WaitingForUsage { until: None },
            "waits for usage",
        ),
        (MissionState::Paused, "paused"),
    ] {
        home.missions[3].state = state;
        let shown = draw(&Missions::default(), &home, 90);
        assert!(shown.contains(&format!(" {says}")), "{shown}");
        assert!(!shown.contains('%') || !shown.contains("limit"), "{shown}");
    }
}

#[test]
fn a_mission_has_the_sign_of_a_session_in_the_same_state() {
    let mut home = home();
    let until = Some(NOW + 3_600);
    for (mission, state) in [
        (MissionState::NeedsYou, SessionState::NeedsYou),
        (MissionState::Working, SessionState::Working),
        (
            MissionState::WaitingForUsage { until },
            SessionState::WaitingForUsage { until },
        ),
        (MissionState::Done, SessionState::Done),
    ] {
        let session = Session {
            state,
            ..session("s", "Session", 0, Role::Chat)
        };
        home.missions[3].state = mission;
        let own = sign(&home.missions[3], &home);
        let mut mark = tiles::sign(&session, &home);
        if let Piece::Text {
            tone: tone @ Tone::Spin(_),
            ..
        } = &mut mark
        {
            // A mission spans clients, so only its sessions have a client pattern.
            assert_eq!(mission, MissionState::Working);
            *tone = Tone::Working;
        }
        assert_eq!(own, mark, "{mission:?}");
    }
}

/// A question looks the same in the queue, in the sessions, and here.
#[test]
fn a_mission_that_needs_you_has_the_sign_of_its_request() {
    let mut home = home();
    home.missions[3].state = MissionState::NeedsYou;
    let chat = Session {
        state: SessionState::NeedsYou,
        ..session("ship", "Ship 0.8", 0, Role::Chat)
    };
    let mut need = crate::sample::busy().needs.remove(0);
    (need.session, need.mission) = (Some("ship".into()), Some("ship".into()));
    // Finished work can come first in the queue, but nothing waits for that.
    let review = Need {
        kind: NeedKind::Review,
        ..need.clone()
    };
    for (kind, mark) in [
        (NeedKind::Permission, "!"),
        (NeedKind::Question, "?"),
        (NeedKind::SignIn, "◇"),
    ] {
        need.kind = kind;
        home.needs = vec![review.clone(), need.clone()];
        assert_eq!(sign(&home.missions[3], &home), tiles::sign(&chat, &home));
        let rows = text(&Missions::default().lines(&home, &tall(48, 6)));
        let first = format!(" {mark} Ship 0.8  active, needs you\n");
        assert!(rows.starts_with(&first), "{rows}");
    }
}

// [missions.list] A request can outlive the last scheduled check.
#[test]
fn a_question_shows_whether_checks_continue() {
    let mut home = many(1);
    let part = Missions::default();
    home.missions[0].state = MissionState::NeedsYou;
    home.missions[0].auto_stop = Some(Default::default());
    for (next, state, action) in [
        (Some(NOW + 300), "active", MissionAct::Pause),
        (None, "paused", MissionAct::Resume),
        (Some(NOW + 60), "active", MissionAct::Pause),
    ] {
        home.missions[0].next_check = next;
        for width in [32, 40, 60, 80] {
            let lines = part.lines(&home, &tall(width, 6));
            let rows = text(&lines);
            assert!(rows.contains(&format!("{state}, needs you")), "{rows}");
            assert!(Action::of(&home.missions[0]).contains(&Action::Set(action)));
            for row in lines {
                let cells: usize = row.left.iter().chain(&row.right).map(Piece::width).sum();
                let gap = 2 * usize::from(!row.left.is_empty() && !row.right.is_empty());
                assert!(usize::from(row.indent) + cells + gap <= usize::from(width));
            }
        }
        let compact = text(&part.lines(&home, &tall(24, 1)));
        assert!(compact.contains("needs you"), "{compact}");
    }
}

// [missions.list] Pausing does not dismiss a question.
#[test]
fn a_manual_pause_keeps_a_request_and_offers_resume() {
    let mut home = many(1);
    let mut need = crate::sample::busy().needs.remove(0);
    need.kind = NeedKind::Question;
    need.mission = Some(home.missions[0].id.clone());
    home.needs.push(need);
    let part = Missions::default();
    for (current, next, label, action) in [
        (
            MissionState::NeedsYou,
            Some(NOW + 60),
            "active",
            MissionAct::Pause,
        ),
        (MissionState::Paused, None, "paused", MissionAct::Resume),
        (
            MissionState::NeedsYou,
            Some(NOW + 60),
            "active",
            MissionAct::Pause,
        ),
    ] {
        home.missions[0].state = current;
        home.missions[0].next_check = next;
        home.missions[0].auto_stop = None;
        for width in [40, 60, 80] {
            let rows = text(&part.lines(&home, &tall(width, 6)));
            assert!(rows.contains(&format!("{label}, needs you")), "{rows}");
            assert_eq!(sign(&home.missions[0], &home), queue::sign(&home.needs[0]));
        }
        assert!(Action::of(&home.missions[0]).contains(&Action::Set(action)));
        assert_eq!(active(&home.missions[0]), next.is_some());
    }
    home.missions[0].state = MissionState::Paused;
    home.missions[0].next_check = None;
    home.needs[0].kind = NeedKind::Review;
    assert!(!text(&part.lines(&home, &tall(80, 6))).contains("needs you"));
}

/// The row has fewer cells for it.
#[test]
fn the_row_and_the_foot_name_the_same_time() {
    let mut home = many(1);
    let cx = Cx {
        now: NOW + 47 * 60,
        ..tall(76, 1)
    };
    for (left, row, foot) in [
        (44 * 60, "7:31p", "in 44m"),
        (3_590, "7:47p", "7:47pm"),
        (30 * 3_600, "Thu 12:47a", "Thu 12:47am"),
        (9 * 86_400, "31 Dec", "31 Dec"),
    ] {
        home.missions[0].next_check = Some(cx.now + left);
        let part = entered(&home, &cx);
        let shown = text(&part.lines(&home, &cx));
        assert!(shown.ends_with(&format!(" {row}")), "{shown}");
        let said = part.foot(&home, &cx);
        let said = fit::line(said.left, said.right, 76).text();
        assert!(said.contains(&format!("next check {foot} ")), "{said}");
    }
}

#[test]
fn a_mission_that_waits_for_usage_says_until_when() {
    let mut home = home();
    let mut shown = |until, width| {
        home.missions[2].state = MissionState::WaitingForUsage { until };
        let row = Missions::default().lines(&home, &tall(width, 3)).remove(1);
        row.text().rsplit("  ").next().unwrap().trim().to_owned()
    };
    let at = Some(NOW + 44 * 60);
    assert_eq!(shown(at, 76), "waits until 6:44p");
    assert_eq!(shown(at, 30), "until 6:44p");
    assert_eq!(shown(at, 25), "6:44p");
    // The time has come, and the daemon hasn't said yet what happened.
    assert_eq!(shown(Some(NOW), 76), "waits for usage");
    assert_eq!(shown(None, 28), "waits");
}

/// What the sign and the words of the row say never changes its height or the others.
#[test]
fn a_small_pane_shows_the_first_missions_and_how_many_more_there_are() {
    let shown = |home: &Home, rows| {
        let lines = Missions::default().lines(home, &tall(48, rows));
        lines.into_iter().map(|line| line.key).collect::<Vec<_>>()
    };
    let one = many(1);
    assert_eq!((shown(&one, 0).len(), shown(&one, 1).len()), (0, 1));
    assert_eq!(shown(&one, 2), ["m0", "m0"]);
    let three = many(3);
    assert_eq!(shown(&three, 1), [""; 0]);
    assert_eq!(shown(&three, 2), ["m0", "rest"]);
    assert_eq!(shown(&three, 3), ["m0", "m1", "m2"]);
    assert_eq!(shown(&three, 5), ["m0", "m1", "m2"]);
    assert_eq!(shown(&three, 6).len(), 6);
    let thirty = many(30);
    assert_eq!(shown(&thirty, 4), ["m0", "m1", "m2", "rest"]);
    let words = text(&Missions::default().lines(&thirty, &tall(48, 4)));
    assert!(words.ends_with(" ↓ 27 more"), "{words}");
    assert_eq!(shown(&thirty, 29).len(), 29);
    assert_eq!(shown(&thirty, 30).len(), 30);
    // Without a number for the rows, the part is as short as it can be.
    assert_eq!(Missions::default().lines(&thirty, &cx(48)), []);
}

#[test]
fn the_row_below_the_last_mission_opens_the_whole_list() {
    let home = many(30);
    let cx = tall(48, 4);
    let mut part = entered(&home, &cx);
    let go = |part: &mut Missions, codes: &[Code]| press_in(part, &home, &cx, codes);
    go(&mut part, &[Code::Down, Code::Down, Code::Down]);
    assert_eq!(
        (at(&part, &home, &cx).as_str(), part.open()),
        ("rest", false)
    );
    assert_eq!(go(&mut part, &[Code::Down]), Did::Pass);
    assert_eq!(foot(&part, &home, 48), "↵ show all");
    go(&mut part, &[Code::Enter]);
    assert_eq!((at(&part, &home, &cx).as_str(), part.open()), ("m3", true));
    assert_eq!(part.lines(&home, &cx).len(), 30);
    go(&mut part, &[Code::End]);
    assert_eq!(at(&part, &home, &cx), "m29");

    // Esc closes it, and the highlight stays on its mission, which keeps a row.
    go(&mut part, &[Code::Esc]);
    assert!(!part.open());
    let keys: Vec<_> = part
        .lines(&home, &cx)
        .into_iter()
        .map(|line| line.key)
        .collect();
    assert_eq!(keys, ["m0", "m1", "m29", "rest"]);
    assert_eq!(at(&part, &home, &cx), "m29");
    assert_eq!(go(&mut part, &[Code::Esc]), Did::Pass);
    go(&mut part, &[Code::Up]);
    assert_eq!(at(&part, &home, &cx), "m1");
}

// [missions.list]
#[test]
fn the_heading_counts_them_and_leads_to_the_archived_ones() {
    let mut home = home();
    // Its row says nothing about these days.
    home.missions[0].fuel = fuel(0, 610);
    assert_eq!(
        heading(&home, 60),
        "❖ Missions · 2 active · 1 paused  1 archived"
    );
    assert_eq!(
        heading(&home, 48),
        "❖ Missions · 2 active · 1 paused  1 archived"
    );
    assert_eq!(heading(&home, 40), "❖ Missions · 2 active  1 archived");
    assert_eq!(heading(&home, 34), "❖ Missions · 2 active");

    // It has the highlight above the first mission, because the archived ones have no row.
    let cx = tall(76, 5);
    let mut part = entered(&home, &cx);
    assert_eq!(at(&part, &home, &cx), "ship");
    assert_eq!(press(&mut part, &home, &[Code::Up]), Did::Done);
    assert_eq!(at(&part, &home, &cx), "");
    assert_eq!(foot(&part, &home, 48), "↵ show archived");
    press(&mut part, &home, &[Code::Enter]);
    assert!(part.open());
    let shown = text(&part.lines(&home, &cx));
    assert!(
        shown.ends_with(">▾ 1 archived\n ○ Last year         3d"),
        "{shown}"
    );
    press(&mut part, &home, &[Code::Down]);
    assert_eq!(at(&part, &home, &cx), "gone");
    assert_eq!(
        press(&mut part, &home, &[Code::Enter, Code::Enter]),
        open_session("gone")
    );
    press(&mut part, &home, &[Code::Up, Code::Left]);
    assert!(draw(&part, &home, 76).ends_with(">▸ 1 archived"));
    press(&mut part, &home, &[Code::Esc]);
    assert!(!part.open());

    // The word in the heading does the same for the pointer, and the heading opens and closes
    // the list.
    let mut part = Missions::default();
    part.tap(&Tap("archived".into()), &home, &cx);
    assert!(draw(&part, &home, 76).contains(">▾ 1 archived"));
    part.tap(&Tap("count".into()), &home, &cx);
    assert!(!part.open());

    // All of them are paused, and then there is none.
    for mission in &mut home.missions {
        if mission.state != MissionState::Archived {
            mission.state = MissionState::Paused;
        }
    }
    assert_eq!(heading(&home, 60), "❖ Missions · 3 paused  1 archived");
    home.missions.clear();
    assert_eq!(heading(&home, 60), "");
    assert_eq!(Missions::default().lines(&home, &cx), []);
}

#[test]
fn right_on_the_heading_goes_to_the_sessions_when_they_stand_beside_it() {
    let home = home();
    let mut part = Missions::default();
    let mut pane = cx(48);
    pane.tiles = true;
    let right = Key::plain(Code::Right);
    assert_eq!(part.key(right, &home, &pane), Did::Pass);
    assert_eq!(part.key(right, &home, &cx(48)), Did::Done);
    assert!(part.open());
}

// [screen.rows] [missions.list]
#[test]
fn wrapped_choices_stay_in_view_below_a_long_brief() {
    let home = home();
    let pane = tall(36, 3);
    let mut part = entered(&home, &pane);
    press_in(&mut part, &home, &pane, &[Code::Right, Code::Down]);
    let mut scroll = Scroll::default();
    for word in ["Archive", "Open chat"] {
        let stack = Stack {
            parts: vec![(Which::Missions, part.lines(&home, &pane))],
            open: true,
            ..Stack::default()
        };
        let frame = stack.place(39, 8, &mut scroll);
        let selected = &frame.rows[frame.target().unwrap()];
        assert!(selected.spots.iter().any(|spot| {
            matches!(&spot.what, What::Words(text, Tone::On) if text.as_str().trim() == word)
        }));
        press_in(&mut part, &home, &pane, &[Code::Up]);
    }
}

// [screen.widths] [missions.list]
#[test]
fn enter_runs_the_highlighted_action_in_a_wrapped_mission_reader() {
    let home = home();
    let pane = Cx {
        tiles: true,
        ..cx(36)
    };
    let mut part = entered(&home, &pane);
    press_in(&mut part, &home, &pane, &[Code::Enter, Code::Down]);
    let archive = Did::And(Then::Ask(HomeRequest::Mission {
        id: "ship".into(),
        act: MissionAct::Archive,
    }));
    for (word, expected) in [("Archive", archive), ("Open chat", open_session("ship"))] {
        let rows = part.preview("ship", &home, &pane);
        let selected = rows.iter().find(|row| row.marked).unwrap();
        assert!(selected.left.iter().any(|piece| {
            matches!(piece, Piece::Text { text, tone: Tone::On, .. } if text.trim() == word)
        }));
        assert_eq!(press_in(&mut part, &home, &pane, &[Code::Enter]), expected);
        press_in(&mut part, &home, &pane, &[Code::Up]);
    }
}

// [screen.rows] [missions.list]
#[test]
fn wrapped_choices_stay_visible_when_the_detail_just_fits() {
    let mut home = home();
    home.missions[2].limit = Some(50);
    home.missions[2].fuel.as_mut().unwrap().gap = Some(Gap::All);
    let pane = tall(36, 3);
    for rows in 8..=16 {
        let mut scroll = Scroll::default();
        let mut actions = entered(&home, &pane);
        press_in(
            &mut actions,
            &home,
            &pane,
            &[Code::Down, Code::Right, Code::Down],
        );
        assert_eq!(actions.action, Action::Set(MissionAct::Archive));
        for word in ["Archive", "Open chat"] {
            let stack = Stack {
                parts: vec![(Which::Missions, actions.lines(&home, &pane))],
                open: true,
                ..Stack::default()
            };
            let frame = stack.clone().place(39, rows, &mut scroll);
            assert_eq!(frame, stack.place(39, rows, &mut scroll));
            assert!(frame.rows.iter().flat_map(|row| &row.spots).any(|spot| {
                matches!(&spot.what, What::Words(text, Tone::On) if text.as_str().trim() == word)
            }), "{word} at 39x{rows}");
            press_in(&mut actions, &home, &pane, &[Code::Up]);
        }
    }
}

// [screen.rows] [missions.list]
#[test]
fn wrapped_choices_in_a_mission_come_before_the_workers() {
    let home = home();
    let pane = tall(36, 3);
    let mut part = entered(&home, &pane);
    let mut key = |code| {
        assert_eq!(press_in(&mut part, &home, &pane, &[code]), Did::Done);
        (part.at.clone(), part.action)
    };
    let (mission, _) = key(Code::Right);
    assert_eq!(
        key(Code::Down),
        (mission.clone(), Action::Set(MissionAct::Archive))
    );
    assert_eq!(key(Code::Up), (mission, Action::Open));
    key(Code::Down);
    assert!(matches!(key(Code::Down).0, Row::Worker(..)));
}

// [missions.list]
#[test]
fn right_shows_the_brief_the_use_the_workers_the_log_and_what_can_be_done() {
    let mut home = home();
    let cx = tall(76, 3);
    let mut part = entered(&home, &cx);
    let before = text(&part.lines(&home, &cx));
    press(&mut part, &home, &[Code::Right]);
    assert_eq!(
        text(&part.lines(&home, &cx)),
        ">● Ship 0.8  vap    working
   The parser is merged. One worker is fixing two screen tests.
   Ship the new version.
   More.
   /src/vapor   next check in 20m   any model
   118 fuel in 7 days   12,690 in all
   One fuel is one US cent at API prices.
   ● Fix the two failing screen tests  Sol high  2m
   4m   Manager   Started w1 for the screen tests.
   2h   Worker 0  The build failed.
    Open chat    Pause    Check now    Archive
 ○ Docs      hlp    Thu 10a
 ○ Another   vap     paused"
    );
    // Left goes back to exactly what was there.
    press(&mut part, &home, &[Code::Left]);
    assert_eq!(text(&part.lines(&home, &cx)), before);
    assert!(!part.open());

    // Down goes through the workers, and moving on closes what was shown.
    press(&mut part, &home, &[Code::Right, Code::Down]);
    assert_eq!(
        foot(&part, &home, 90).split("  ").last(),
        Some("↵ open session")
    );
    assert_eq!(
        press(&mut part, &home, &[Code::Enter]),
        open_session("ship-w1")
    );
    press(&mut part, &home, &[Code::Down]);
    assert_eq!(
        (at(&part, &home, &cx).as_str(), part.open()),
        ("docs", false)
    );

    // The manager of this one has said nothing yet. It is close to its limit.
    let docs = &mut home.missions[2];
    docs.limit = Some(50);
    docs.fuel.as_mut().unwrap().gap = Some(Gap::All);
    press(&mut part, &home, &[Code::Right]);
    let shown = text(&part.lines(&home, &tall(36, 3)));
    let docs: Vec<_> = shown
        .lines()
        .skip_while(|row| !row.contains("Docs"))
        .collect();
    assert_eq!(
        docs[1..docs.len() - 1],
        [
            "   Ship the new version.",
            "   More.",
            "   /src/help   every 3 days",
            "   next check Thu 10am   Opus, Sol",
            "   46 fuel in 7 days",
            "   at least 46 in all",
            "   92% of its limit of 50 in 7 days",
            "   One fuel is one US cent at API",
            "   prices.",
            "    Open chat    Pause    Check now",
            "    Archive",
        ]
    );
}

// [screen.foot]
#[test]
fn the_bottom_row_writes_out_what_the_highlighted_row_had_to_shorten() {
    let home = home();
    let cx = tall(76, 3);
    let mut part = entered(&home, &cx);
    let foot = |part: &Missions, width| foot(part, &home, width);
    assert_eq!(
        foot(&part, 120),
        "Ship 0.8 · /src/vapor · next check in 20m  ↵ details"
    );
    assert_eq!(
        foot(&part, 80),
        "Ship 0.8 · /src/vapor · next check in 20m  ↵ details"
    );
    assert_eq!(
        foot(&part, 60),
        "Ship 0.8 · /src/vapor · next check in 20m  ↵ details"
    );
    assert_eq!(foot(&part, 48), "Ship 0.8 · /src/vapor  ↵ details");
    press(&mut part, &home, &[Code::Down]);
    assert_eq!(
        foot(&part, 120),
        "Docs · /src/help · every 3 days  ↵ details"
    );
    // It says what Enter does to the highlighted action.
    press(&mut part, &home, &[Code::Right, Code::Right, Code::Right]);
    assert!(foot(&part, 120).ends_with("  ↵ check now"));
}

#[test]
fn the_bottom_row_leaves_out_a_title_that_the_highlighted_row_has_whole() {
    let mut home = home();
    let mut part = entered(&home, &tall(48, 6));
    // Each mission has two rows here, and one row in the panes of `foot`.
    let two = |part: &Missions, home: &Home, width| {
        let foot = part.foot(home, &tall(width, 6));
        fit::line(foot.left, foot.right, width).text()
    };
    let where_and_when = "/src/vapor · next check in 20m  ↵ details";
    assert_eq!(two(&part, &home, 48), where_and_when);
    // This one is whole at 55 cells. Where it isn't, everything else gives way before a letter
    // of it does.
    let title = "Translate the help pages into nine languages";
    home.missions[3].title = title.into();
    assert_eq!(two(&part, &home, 55), where_and_when);
    assert_eq!(foot(&part, &home, 57), format!("{title}  ↵ details"));
    assert_eq!(two(&part, &home, 48), format!("{title}  ↵"));
    assert_eq!(two(&part, &home, 33), "Translate the help pages into…  ↵");
    // An archived mission has one row.
    part.tap(&Tap("archived".into()), &home, &tall(48, 6));
    part.tap(&Tap("mission gone".into()), &home, &tall(48, 6));
    assert!(two(&part, &home, 60).starts_with("Last year · /src/vapor"));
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
        turn: None,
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

/// The heading above the preview of this mission.
fn above(id: &str, home: &Home, width: u16) -> String {
    let head = Missions::default().preview_head(id, home, &beside(width, 60));
    text(&head.unwrap().rows(width, false, false))
}

#[test]
fn the_preview_tells_the_whole_story() {
    let mut home = home();
    home.recent = vec![ran(3)];
    let part = Missions::default();
    let lines = part.preview("ship", &home, &beside(72, 60));
    let shown = text(&lines);
    let rows: Vec<_> = shown.lines().collect();
    assert_eq!(above("ship", &home, 72), " ● Ship 0.8  working");
    assert!(rows[0].contains("Latest") && rows[0].contains("next check in 20m"));
    assert_eq!(
        rows[1].trim(),
        "The parser is merged. One worker is fixing two screen tests."
    );
    let mut before = 0;
    for part in [
        "Workers",
        "Fix the two failing screen tests",
        "cargo test screen",
        "Brief",
        "Ship the new version.",
        "More.",
        "Activity",
        "Started w1 for the screen tests.",
        "The build",
        "failed.",
        "Details",
        "/src/vapor",
        "118 fuel in 7 days",
        "One fuel is one US cent",
    ] {
        let start = shown
            .find(part)
            .unwrap_or_else(|| panic!("{part}\n{shown}"));
        assert!(start > before, "{part}\n{shown}");
        before = start;
    }
    assert!(
        rows.len() < 20 && !shown.contains("screen test 1 passed"),
        "{shown}"
    );
    assert!(lines.iter().all(|line| line.key == "ship"));
    assert_eq!(part.preview("missions", &home, &beside(72, 60)), []);
    assert_eq!(part.preview_head("missions", &home, &beside(72, 60)), None);
}

#[test]
fn a_worker_that_waits_stands_between_the_others_and_the_log() {
    let mut home = home();
    home.missions[3].waiting = vec!["w2 waits for w1: Add the tests".into()];
    let mut part = entered(&home, &tall(76, 5));
    press(&mut part, &home, &[Code::Right]);
    let list = draw(&part, &home, 76);
    let preview = text(&part.preview("ship", &home, &beside(72, 60)));
    for shown in [list, preview] {
        let rows: Vec<_> = shown.lines().filter(|row| !row.trim().is_empty()).collect();
        let row = |words: &str| rows.iter().position(|row| row.contains(words));
        let waits = row("○ w2 waits for w1: Add the tests").unwrap();
        assert!(row("● Fix the two failing screen tests").unwrap() < waits);
        assert!(row("Started w1 for the screen tests.").unwrap() > waits);
    }
}

#[test]
fn a_brief_that_begins_with_the_title_doesnt_say_it_again() {
    let mut home = home();
    let mut part = entered(&home, &tall(76, 5));
    press(&mut part, &home, &[Code::Down, Code::Right]);
    let shown = |home: &Home| {
        let preview = part.preview("docs", home, &beside(72, 60));
        [draw(&part, home, 76), text(&preview)]
    };
    // The daemon takes the title from the first line, without the signs before it. In the
    // preview, the heading has it.
    home.missions[2].brief = "## Docs\n\nWrite all of them.".into();
    for (shown, titles) in shown(&home).iter().zip([1, 0]) {
        assert_eq!(shown.matches("Docs").count(), titles, "{shown}");
        assert_eq!(shown.matches("Write all of them.").count(), 1, "{shown}");
    }
    home.missions[2].brief = "Docs".into();
    for (shown, titles) in shown(&home).iter().zip([1, 0]) {
        assert_eq!(shown.matches("Docs").count(), titles, "{shown}");
    }
}

#[test]
fn a_tap_in_the_preview_selects_the_mission_or_opens_a_worker() {
    let home = home();
    let mut part = Missions::default();
    let cx = beside(72, 60);
    let head = part.preview_head("ship", &home, &cx).unwrap();
    let lines = part.preview("ship", &home, &cx).into_iter();
    let taps = lines.filter_map(|line| line.tap);
    let taps: Vec<_> = head.tap.into_iter().chain(taps).collect();
    let opened: Vec<_> = taps.iter().map(|tap| part.tap(tap, &home, &cx)).collect();
    assert_eq!(opened, [Did::Done, open_session("ship-w1")]);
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
        for line in &lines {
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
    assert_eq!(
        above("ship", &home, 48),
        " ● Move billing to its own service w…  working"
    );
    assert!(
        shown.contains("Move billing to its own service without a\n   minute of rest"),
        "{shown}"
    );
    assert!(shown.find("The parser").unwrap() < shown.find("Move billing").unwrap());
    // Where the heading has all of it, nobody needs to read it twice.
    home.missions[3].title = "Move billing to its own service".into();
    let below = |home: &Home, width| {
        let shown = text(&Missions::default().preview("ship", home, &beside(width, 60)));
        shown.contains("   Move billing to its own service\n")
    };
    assert_eq!(
        above("ship", &home, 45),
        " ● Move billing to its own service  working"
    );
    assert!(!below(&home, 45));
    assert!(below(&home, 44));
    home.missions[3].state = MissionState::NeedsYou;
    assert!(below(&home, 45));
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
    let mut part = entered(&home, &tall(76, 5));
    press(&mut part, &home, &[Code::Right]);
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
    let mut part = entered(&home, &tall(76, 5));
    press(&mut part, &home, &[Code::Right]);
    let list = draw(&part, &home, 76);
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
    let mut part = entered(&home, &tall(76, 5));
    press(&mut part, &home, &[Code::Right]);
    let entries = |lines: &[Line]| text(lines).matches("Entry").count();
    assert_eq!(entries(&part.lines(&home, &tall(76, 40))), NEWEST);
    assert_eq!(entries(&part.preview("ship", &home, &beside(72, 60))), 9);
}

// [missions.stop] A past report is separate from Pause and Resume, including across redraws.
#[test]
fn only_a_current_report_can_resume_past_its_deadline() {
    for width in [40, 60, 80] {
        let mut home = Home::empty();
        let mut row = mission("ship", "Ship", MissionState::Paused);
        row.report_pause = Some(ReportPause::Resume { revision: 17 });
        home.missions.push(row);
        let cx = tall(width, 15);
        let mut part = entered(&home, &cx);
        let _ = part.tap(&Tap("mission ship".into()), &home, &cx);
        let lines = part.lines(&home, &cx);
        let drawn = text(&lines);
        assert!(drawn.contains("report"), "{width}: {drawn}");
        let tap = lines
            .iter()
            .flat_map(|line| &line.left)
            .find_map(|piece| match piece {
                Piece::Text { text, tap, .. } if text.trim() == "Resume past report" => tap.clone(),
                _ => None,
            })
            .unwrap();
        let resume = MissionAct::ResumeAfterReport { revision: 17 };
        assert_eq!(asks(part.tap(&tap, &home, &cx)), ("ship".into(), resume));
        assert_eq!(
            part.tap(&Tap("action resume ship".into()), &home, &cx),
            Did::Done
        );
        let did = press_in(&mut part, &home, &cx, &[Code::Right, Code::Enter]);
        assert_eq!(asks(did), ("ship".into(), resume));
        home.missions[0].report_pause = Some(ReportPause::Resume { revision: 18 });
        part.changed(&home, &cx);
        assert_eq!(part.tap(&tap, &home, &cx), Did::Done);
        assert_eq!(
            press_in(&mut part, &home, &cx, &[Code::Enter]),
            open_session("ship")
        );
    }
}

// [missions.stop]
#[test]
fn the_resume_past_report_action_expires_while_home_is_open() {
    for width in [40, 60, 80] {
        let mut home = Home::empty();
        let mut cx = tall(width, 15);
        let mut row = mission("ship", "Ship", MissionState::Paused);
        row.report_pause = Some(ReportPause::Resume { revision: 17 });
        row.auto_stop = Some(vapor_proto::missions::StopPolicy {
            until: Some(cx.now + 1),
            max_checks: None,
        });
        home.missions.push(row);
        let mut part = entered(&home, &cx);
        let _ = part.tap(&Tap("mission ship".into()), &home, &cx);
        let _ = press_in(&mut part, &home, &cx, &[Code::Right]);
        let before = text(&part.lines(&home, &cx));
        assert!(before.contains("Resume past report"), "{before}");
        cx.now += 1;
        let after = text(&part.lines(&home, &cx));
        assert!(!after.contains("Resume"), "{after}");
        assert!(after.contains("limit"), "{after}");
        assert_eq!(
            part.tap(&Tap("action report-17 ship".into()), &home, &cx),
            Did::Done
        );
        assert_eq!(press_in(&mut part, &home, &cx, &[Code::Enter]), Did::Done);
    }
}

// [missions.chat]
#[test]
fn actions_name_the_mission_and_change_with_its_state() {
    let mut home = home();
    let cx = tall(76, 5);
    let mut part = entered(&home, &cx);
    let keys = [Code::Right, Code::Right, Code::Enter];
    let did = press(&mut part, &home, &keys);
    assert_eq!(asks(did), ("ship".into(), MissionAct::Pause));
    // Pausing and resuming are one switch. Another action never takes its place.
    home.missions[3].state = MissionState::Paused;
    part.changed(&home, &cx);
    let did = press(&mut part, &home, &[Code::Enter]);
    assert_eq!(asks(did), ("ship".into(), MissionAct::Resume));
    home.missions[3].state = MissionState::Working;
    part.changed(&home, &cx);
    let did = press(&mut part, &home, &[Code::Right, Code::Enter]);
    assert_eq!(asks(did), ("ship".into(), MissionAct::CheckNow));
    home.missions[3].state = MissionState::Paused;
    part.changed(&home, &cx);
    assert_eq!(
        press(&mut part, &home, &[Code::Enter]),
        open_session("ship")
    );
    let keys = [Code::Right, Code::Right, Code::Enter];
    let did = press(&mut part, &home, &keys);
    assert_eq!(asks(did), ("ship".into(), MissionAct::Archive));
}

// [missions.list]
#[test]
fn a_mission_that_goes_away_leaves_the_highlight_to_its_neighbour() {
    let mut home = home();
    let cx = tall(76, 5);
    let mut part = entered(&home, &cx);
    press(&mut part, &home, &[Code::Down, Code::Right, Code::Right]);
    home.missions[2].state = MissionState::Archived;
    part.changed(&home, &cx);
    assert_eq!(
        (at(&part, &home, &cx).as_str(), part.open()),
        ("old", false)
    );
    // Nothing that was meant for the other one happens to this one.
    assert_eq!(press(&mut part, &home, &[Code::Enter]), Did::Done);
    assert_eq!(part.inspected(), Some("old"));
    assert_eq!(press(&mut part, &home, &[Code::Enter]), open_session("old"));

    // Where the archived ones show, it takes the highlight along.
    part.tap(&Tap("archived".into()), &home, &cx);
    part.go_to(Row::Mission("ship".into()), &home, &cx);
    home.missions[3].state = MissionState::Archived;
    part.changed(&home, &cx);
    assert!(part.open());
    assert_eq!(at(&part, &home, &cx), "ship");
    let did = press(&mut part, &home, &[Code::Right, Code::Right, Code::Enter]);
    assert_eq!(asks(did), ("ship".into(), MissionAct::Reopen));

    // Nothing is left at all.
    home.missions.clear();
    part.changed(&home, &cx);
    assert_eq!(press(&mut part, &home, &[Code::Enter]), Did::Pass);
    assert!(!part.open());
}

#[test]
fn a_tap_reveals_the_actions_and_only_open_chat_opens_the_pane() {
    let home = home();
    let cx = tall(38, 5);
    let mut part = entered(&home, &cx);
    let row = Tap("mission docs".into());
    assert_eq!(part.tap(&row, &home, &cx), Did::Done);
    assert_eq!(
        (at(&part, &home, &cx).as_str(), part.open()),
        ("docs", true)
    );
    let lines = part.lines(&home, &cx);
    let pieces = lines.iter().flat_map(|line| &line.left);
    let tap = |word: &str| {
        let mut pieces = pieces.clone();
        pieces.find_map(|piece| match piece {
            Piece::Text { text, tap, .. } if text.trim() == word => tap.clone(),
            _ => None,
        })
    };
    assert_eq!(
        part.tap(&tap("Open chat").unwrap(), &home, &cx),
        open_session("docs")
    );
    let did = part.tap(&tap("Check now").unwrap(), &home, &cx);
    assert_eq!(asks(did), ("docs".into(), MissionAct::CheckNow));
    // A tap on the words of the brief is a tap on the mission.
    let brief = lines.iter().find(|line| line.text() == "More.").unwrap();
    assert_eq!(brief.tap.as_ref(), Some(&row));
}

#[test]
fn letters_go_to_the_prompt_and_esc_goes_back_one_step_at_a_time() {
    let home = many(30);
    let cx = tall(76, 4);
    let mut part = entered(&home, &cx);
    let mut go = |code| {
        let did = press_in(&mut part, &home, &cx, &[code]);
        (did, part.open, part.more)
    };
    assert_eq!(go(Code::Char('p')), (Did::Pass, false, false));
    assert_eq!(go(Code::Up), (Did::Pass, false, false));
    go(Code::Down);
    go(Code::Down);
    go(Code::Down);
    assert_eq!(go(Code::Enter), (Did::Done, true, false));
    assert_eq!(go(Code::Right), (Did::Done, true, true));
    assert_eq!(go(Code::Esc), (Did::Done, true, false));
    assert_eq!(go(Code::Esc), (Did::Done, false, false));
    assert_eq!(go(Code::Esc), (Did::Pass, false, false));
}

// [missions.list]
#[test]
fn the_last_archived_mission_stays_within_reach_for_seven_days() {
    for width in [34, 54, 80] {
        let mut home = home();
        home.missions.truncate(1);
        let mut cx = tall(width, 10);
        home.missions[0].updated = NOW - WEEK + 1;
        let mut part = entered(&home, &cx);
        assert_eq!(part.lines(&home, &cx), []);
        assert_eq!(heading(&home, width), "❖ Missions  1 archived");
        assert_eq!(part.key(Key::plain(Code::Up), &home, &cx), Did::Pass);
        part.key(Key::plain(Code::Enter), &home, &cx);
        assert!(text(&part.lines(&home, &cx)).contains("▾ 1 archived\n ○ Last year"));
        press(&mut part, &home, &[Code::Down]);
        assert_eq!(part.key(Key::plain(Code::Enter), &home, &cx), Did::Done);
        let did = part.key(Key::plain(Code::Enter), &home, &cx);
        assert_eq!(did, open_session("gone"));
        cx.now += 1;
        part.changed(&home, &cx);
        assert!(!part.open());
        assert_eq!(part.lines(&home, &cx), []);
        assert_eq!(part.head(&home, &cx), None);
        assert_eq!(part.key(Key::plain(Code::Enter), &home, &cx), Did::Pass);
    }
}

// [screen.widths]
#[test]
fn every_row_fits_at_every_width() {
    let mut full = home();
    let long = "整理所有翻译文件 🚀 and move the billing service without a minute of rest for anybody here";
    full.missions[1].title = format!("{long}, ever");
    full.missions[2].title = long.into();
    full.missions[2].state = MissionState::WaitingForUsage {
        until: Some(NOW + 3 * 86_400 + 42 * 60),
    };
    full.missions[3].limit = Some(100);
    full.missions[3].fuel = fuel(987_654, 9_876_543);
    assert_eq!(long.width(), 90);
    let homes = [home(), full, many(1), many(3), many(30)];
    // One row for each mission, and two where all of them can have two.
    for (home, rows) in homes.iter().flat_map(|home| [(home, 4), (home, 9)]) {
        for width in 30..=200 {
            let cx = tall(width, rows);
            let mut part = entered(home, &cx);
            let mut lines = part.lines(home, &cx);
            // The loop cuts the words of a log and of a worker's row.
            press_in(&mut part, home, &cx, &[Code::Right]);
            let more = part.lines(home, &cx).into_iter();
            lines.extend(more.filter(|line| line.indent == 0));
            part.unfold(home, &cx);
            let more = part.lines(home, &cx).into_iter();
            lines.extend(more.filter(|line| line.indent == 0));
            for line in lines {
                let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
                let (left, right) = (cells(&line.left), cells(&line.right));
                let gap = 2 * usize::from(left > 0 && right > 0);
                let all = usize::from(line.indent) + left + gap + right;
                let words = line.text();
                assert!(all <= width.into(), "{width}: {words}");
                // A title that is cut has a third of the pane.
                let title = line.left.get(2).map_or(0, Piece::width);
                let enough = title + 1 >= usize::from(width / 3).min(32);
                let whole = line.indent > 0 || !words.contains('…');
                assert!(whole || enough, "{width}: {words}");
            }
            let (heading, foot) = (heading(home, width), foot(&part, home, width));
            assert!(heading.width() <= width.into() && foot.width() <= width.into());
        }
    }
}

// [screen.widths]
/// A wider pane never takes a word away or makes one shorter. Titles get what is left over.
#[test]
fn nothing_gets_shorter_in_a_wider_pane() {
    let mut close = home();
    close.missions[3].limit = Some(120);
    let mut waits = home();
    waits.missions[2].state = MissionState::WaitingForUsage {
        until: Some(NOW + 40 * 3_600),
    };
    for home in [home(), close, waits, many(3)] {
        let cells = |width| {
            let lines = Missions::default().lines(&home, &tall(width, 5));
            let row = |line: Line| {
                let words = |piece: &Piece| match piece {
                    Piece::Text { text, .. } => text.trim().width(),
                    piece => piece.width(),
                };
                let left = line.left[3..].iter().map(words).sum::<usize>();
                let right = line.right.iter().map(words).sum::<usize>();
                (left, right)
            };
            lines.into_iter().map(row).collect::<Vec<_>>()
        };
        for width in 34..200 {
            for (small, large) in cells(width).into_iter().zip(cells(width + 1)) {
                assert!(small.0 <= large.0 && small.1 <= large.1, "{width}");
            }
        }
    }
}

proptest! {
    // Whatever the person presses while missions come and go, one row has the highlight, or the
    // heading has it.
    #[test]
    fn one_row_always_has_the_highlight(
        steps in proptest::collection::vec((0usize..15, 0usize..4, 0usize..7), 1..60),
    ) {
        let mut home = home();
        let mut cx = tall(76, 5);
        let mut part = entered(&home, &cx);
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
                    cx.room = [None, Some(1), Some(3), Some(40)][which];
                    part.changed(&home, &cx);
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
            prop_assert_eq!(marked, usize::from(part.at != Row::Head));
        }
    }
}

#[test]
fn auto_stop_finished_and_failed_missions_render_at_narrow_and_wide_sizes() {
    use vapor_proto::missions::StopPolicy;

    let mut home = Home::empty();
    let mut finished = mission("done", "Verify DNS", MissionState::Done);
    finished.code = "vap".into();
    finished.status = "DNS records propagated.".into();
    finished.auto_stop = Some(StopPolicy {
        max_checks: Some(3),
        until: None,
    });
    let mut failed = mission("fail", "Check release", MissionState::Paused);
    failed.code = "vap".into();
    failed.status = "Ended as failed after no answer before the deadline.".into();
    failed.auto_stop = Some(StopPolicy {
        max_checks: Some(2),
        until: Some(NOW + 1_800),
    });
    failed.failed = true;
    let mut paused_at_bound = mission("ask", "Wait for build", MissionState::NeedsYou);
    paused_at_bound.code = "vap".into();
    paused_at_bound.status = "Paused at the check limit.".into();
    paused_at_bound.auto_stop = Some(StopPolicy {
        max_checks: Some(2),
        until: Some(NOW + 1_800),
    });
    home.missions = vec![finished, failed, paused_at_bound];
    assert!(heading(&home, 80).contains("1 complete"));
    assert!(heading(&home, 80).contains("2 paused"));

    // Both layouts distinguish a completed brief from pauses and failures.
    for width in [48, 76] {
        let drawn = text(&Missions::default().lines(&home, &tall(width, 3)));
        assert!(drawn.contains("Verify DNS"), "{width}: {drawn}");
        assert!(drawn.contains("complete"), "{width}: {drawn}");
        assert!(drawn.contains("Wait for build"), "{width}: {drawn}");
        assert!(drawn.contains("needs you"), "{width}: {drawn}");
        assert!(drawn.contains("✗ Check release"), "{width}: {drawn}");
        assert!(drawn.contains("failed"), "{width}: {drawn}");
    }

    // Expanded details for bound-paused mission offer Resume + Archive (not Pause/Check now)
    // and format sub-hour deadlines as wall clock time (`until 6:30pm`, never `until in 30m`).
    let cx = tall(76, 20);
    let mut part = entered(&home, &cx);
    press_in(&mut part, &home, &cx, &[Code::Right]);
    let bound_details = draw(&part, &home, 76);
    assert!(
        bound_details.contains("stops when the brief is met, max 2 checks, until 6:30pm"),
        "{bound_details}"
    );
    assert!(
        bound_details.contains("    Open chat    Resume    Archive\n"),
        "{bound_details}"
    );
    assert!(!bound_details.contains("Check now"), "{bound_details}");
    assert!(!bound_details.contains(" Pause "), "{bound_details}");

    // A stopped schedule has no future checks.
    press_in(&mut part, &home, &cx, &[Code::Esc, Code::Down, Code::Right]);
    let details = draw(&part, &home, 76);
    assert!(
        details.contains("Brief complete. Checks stopped."),
        "{details}"
    );
    assert!(
        details.contains("    Open chat    Resume    Archive\n"),
        "{details}"
    );
    assert!(!details.contains("Check now"), "{details}");
    assert!(!details.contains(" Pause "), "{details}");
}

// [missions.stop] [queue.changed] A separate approval can arrive while
// the report is open. An earlier tap must not archive the new question.
#[test]
fn a_finished_report_leads_to_chat_and_a_new_request_leads_to_the_queue() {
    for width in [40, 60, 80, 124, 219] {
        let mut home = crate::sample::mission_report();
        let id = home.missions[0].id.clone();
        let cx = tall(width, 30);
        assert!(heading(&home, width).contains("1 report"));
        let mut part = entered(&home, &cx);
        press_in(&mut part, &home, &cx, &[Code::Enter]);
        let shown = draw(&part, &home, width);
        assert!(
            shown.contains("report ready") && shown.contains("2 unassigned"),
            "{width}: {shown}"
        );
        assert!(text(&part.preview(&id, &home, &cx)[..2]).contains("checks stopped"));
        assert!(!shown.contains("Needs you") && !shown.contains("Review request"));
        assert!(matches!(
            press_in(&mut part, &home, &cx, &[Code::Enter]),
            Did::And(Then::Ask(HomeRequest::Open { session, .. })) if session == id
        ));

        let mut request = crate::sample::busy().needs.remove(0);
        request.kind = NeedKind::Permission;
        request.text = "Change the brief?".into();
        request.mission = Some(id.clone());
        home.needs.push(request);
        home.missions[0].state = MissionState::NeedsYou;
        part.changed(&home, &cx);
        let pending = draw(&part, &home, width);
        assert!(
            pending.contains("Review request") && pending.contains("Change the brief?"),
            "{width}: {pending}"
        );
        assert!(!pending.contains("Archive"), "{pending}");
        assert_eq!(
            part.tap(&Tap(format!("action archive {id}")), &home, &cx),
            Did::Done
        );
        let review = Key {
            ctrl: true,
            ..Key::plain(Code::Char('g'))
        };
        assert!(matches!(
            part.key(review, &home, &cx),
            Did::And(Then::Tap(Which::Queue, target)) if target == queue::item(&home.needs[0])
        ));
        home.needs.clear();
        home.missions[0].state = MissionState::Done;
        part.changed(&home, &cx);
        press_in(&mut part, &home, &cx, &[Code::Enter]);
        let restored = draw(&part, &home, width);
        assert!(
            !restored.contains("Review request") && restored.contains("report ready"),
            "{restored}"
        );
    }
}

// [missions.chat] [queue.person-answers] An unanswered decision protects
// the mission from archive while the agent works on the person's question.
#[test]
fn waiting_for_evidence_stays_quiet_without_reopening_archive() {
    let mut home = crate::sample::mission_report();
    let id = home.missions[0].id.clone();
    let mut need = crate::sample::busy().needs.remove(0);
    need.kind = NeedKind::Question;
    need.mission = Some(id.clone());
    need.care = false;
    need.unchecked = false;
    need.failed = false;
    need.decision = Some(vapor_proto::home::Decision {
        requested: true,
        comparison: true,
        original: None,
    });
    home.needs.push(need);
    let archive = Action::Set(MissionAct::Archive);
    for state in [MissionState::Done, MissionState::Paused] {
        home.missions[0].state = state;
        let mission = &home.missions[0];
        assert!(request(mission, &home).is_none());
        assert!(!Action::available(mission, &home, NOW).any(|a| a == archive));
        let cx = tall(60, 25);
        let mut part = entered(&home, &cx);
        press_in(&mut part, &home, &cx, &[Code::Enter]);
        let view = draw(&part, &home, 60);
        assert!(
            !view.contains("Review request") && !view.contains("Archive"),
            "{view}"
        );
        assert_eq!(
            part.tap(&Tap(format!("action archive {id}")), &home, &cx),
            Did::Done
        );
    }
    home.needs.clear();
    assert!(Action::available(&home.missions[0], &home, NOW).any(|a| a == archive));
}

// [missions.stop] [screen.widths] A handoff can change while the report is open.
#[test]
fn a_report_shows_ownership_and_verification_while_open() {
    use vapor_proto::home::FindingLine;
    for width in [40, 60, 80, 124] {
        let mut home = Home::empty();
        let mut report = mission("audit", "Check uploads", MissionState::Done);
        report.auto_stop = Some(Default::default());
        report.status = "The audit found a duplicate upload.".into();
        report.findings = vec![FindingLine {
            repair_status: None,
            text: "Current findings · 1 unassigned".into(),
            mission: None,
        }];
        home.missions.push(report);
        let cx = tall(width, 30);
        let mut part = entered(&home, &cx);
        assert!(text(&part.tile("audit", &home, &cx)).contains("1 unassigned"));
        press_in(&mut part, &home, &cx, &[Code::Right]);
        assert!(
            draw(&part, &home, width).contains("1 unassigned"),
            "{width}"
        );
        home.missions[0].findings = vec![
            FindingLine {
                repair_status: None,
                text: "Current findings · 1 verified".into(),
                mission: None,
            },
            FindingLine {
                repair_status: None,
                text: "Owner m-fix · archived".into(),
                mission: Some("m-fix".into()),
            },
        ];
        home.missions
            .push(mission("m-fix", "Fix the upload", MissionState::Archived));
        part.changed(&home, &cx);
        let latest = text(&part.tile("audit", &home, &cx));
        assert!(latest.contains("1 verified") && !latest.contains("unassigned"));
        let shown = draw(&part, &home, width);
        assert!(
            shown.contains("Owner m-fix") && shown.contains("1 verified"),
            "{width}: {shown}"
        );
        assert!(!shown.contains("unassigned"));
        assert!(shown.contains("Archive"));
        let link = part
            .lines(&home, &cx)
            .into_iter()
            .find(|line| line.text().contains("Owner m-fix"))
            .unwrap()
            .tap
            .unwrap();
        assert_eq!(part.tap(&link, &home, &cx), Did::Done);
        assert_eq!(at(&part, &home, &cx), "m-fix");
        assert!(part.open());
        home.missions.pop();
        part.changed(&home, &cx);
        let prior = at(&part, &home, &cx);
        assert_eq!(part.tap(&link, &home, &cx), Did::Done);
        assert_eq!(at(&part, &home, &cx), prior);
    }
}

// [missions.list] Refresh the same mission in place as the person replays a check.
#[test]
fn required_checks_and_their_status_fit_narrow_and_wide_details() {
    for width in [32, 48, 100] {
        let mut home = Home::empty();
        let mut m = mission("dns", "Ship", MissionState::Resting);
        m.checks = Some(vapor_proto::missions::Checks {
            required: vec![vapor_proto::verification::Requirement {
                id: "dns".into(),
                digest: "a".repeat(64),
            }],
            problem: Some("Stale result.".into()),
        });
        home.missions.push(m);
        let cx = tall(width, 20);
        let mut part = entered(&home, &cx);
        if cx.narrow() {
            let lines = part.lines(&home, &cx);
            let more = lines
                .iter()
                .flat_map(|line| &line.right)
                .find_map(|piece| match piece {
                    Piece::Text { text, tap, .. } if text.contains('▾') => tap.as_ref(),
                    _ => None,
                });
            assert_eq!(part.tap(more.unwrap(), &home, &cx), Did::Done);
        } else {
            press_in(&mut part, &home, &cx, &[Code::Right]);
        }
        let drawn = draw(&part, &home, width);
        assert!(drawn.contains("Required checks"), "{width}: {drawn}");
        assert!(drawn.contains("Stale"), "{width}: {drawn}");
        home.missions[0].checks.as_mut().unwrap().problem = None;
        part.changed(&home, &cx);
        let drawn = draw(&part, &home, width);
        assert!(drawn.contains("passed"), "{width}: {drawn}");
        assert!(!drawn.contains("Stale"), "{width}: {drawn}");
        assert!(!drawn.contains("aaaaaaaa"), "{width}: {drawn}");
        press_in(&mut part, &home, &cx, &[Code::Esc]);
        assert!(!draw(&part, &home, width).contains("Required checks"));
        assert_eq!(at(&part, &home, &cx), "dns");
    }
}

// [work.request] The same name on a session cannot lend its work to a mission.
#[test]
fn mission_work_leaves_the_list_and_actions_alone() {
    use vapor_proto::work::{Card, Subject};
    for width in [27, 40, 80, 110, 219] {
        let mut home = Home::empty();
        home.missions
            .push(mission("m", "Ship", MissionState::Working));
        let cx = tall(width, 20);
        let mut part = entered(&home, &cx);
        let before = draw(&part, &home, width);
        let owned = Card {
            id: 5,
            owner: Subject::Mission("m".into()),
            title: "Archive".into(),
            status: "Waiting for review".into(),
            next: "Test recovery".into(),
        };
        home.work.push(Card {
            id: 4,
            title: "Wrong owner".into(),
            owner: Subject::Session("m".into()),
            ..owned.clone()
        });
        home.work.push(owned.clone());
        home.work.push(Card {
            id: 6,
            title: "Deploy".into(),
            ..owned
        });
        part.changed(&home, &cx);
        assert_eq!(draw(&part, &home, width), before);
        press_in(&mut part, &home, &cx, &[Code::Right, Code::Right]);
        let drawn = draw(&part, &home, width);
        for detail in [&drawn, &text(&part.preview("m", &home, &cx))] {
            for words in [
                "Request #5",
                "Waiting for review",
                "Next · Test recovery",
                "Deploy",
            ] {
                assert!(detail.contains(words), "{width} missing {words}\n{detail}");
            }
            assert!(!detail.contains("Wrong owner"));
        }
        assert!(
            drawn.find("Pause").unwrap() < drawn.find("Request #5").unwrap(),
            "{drawn}"
        );
        home.work.clear();
        home.work_status = vapor_proto::home::WorkStatus::Unavailable(vec![
            (Subject::Mission("m".into()), 5),
            (Subject::Session("m".into()), 4),
        ]);
        part.changed(&home, &cx);
        let unavailable = draw(&part, &home, width);
        assert!(
            unavailable.contains("Work unavailable") && unavailable.contains("Last seen · #5"),
            "{width}: {unavailable}"
        );
        assert!(!unavailable.contains("Next ·") && !unavailable.contains("#4"));
        home.work_status = Default::default();
        part.changed(&home, &cx);
        assert!(!draw(&part, &home, width).contains("Request #"));
        let action = press_in(&mut part, &home, &cx, &[Code::Enter]);
        assert_eq!(asks(action), ("m".into(), MissionAct::Pause));
    }
}

// [missions.list] [missions.fuel] [screen.rows]
#[test]
fn mission_tiles_keep_their_names_and_metadata_when_the_grid_scrolls() {
    let home = home();
    let mut pane = Cx {
        rows: 2,
        tiles: true,
        ..cx(48)
    };
    let mut part = entered(&home, &pane);
    let grid = part.tiles(&home, &pane);
    assert_eq!(grid.at.as_deref(), Some("ship"));
    assert_eq!(grid.groups.len(), 1);
    assert_eq!(grid.groups[0].items, ["ship", "docs", "old"]);
    Part::go_to(&mut part, "docs", &home, &pane);
    assert_eq!(part.tiles(&home, &pane).at.as_deref(), Some("docs"));
    assert!(
        part.tile("docs", &home, &pane)[0]
            .text()
            .contains("Thu 10a")
    );
    assert!(part.tile("missing", &home, &pane).is_empty());
    for width in [26, 36, 40, 47, 56, 76] {
        pane.width = width;
        let rows = part.tile("ship", &home, &pane);
        assert_eq!(rows.len(), 2);
        let title = rows[0].text();
        let details = rows[1].text();
        assert!(
            title.contains("Ship 0.8") && title.contains("working"),
            "{title}"
        );
        if width >= 36 {
            assert!(
                rows[0]
                    .right
                    .contains(&Piece::new(tiles::project_color("vapor"), "vapor"))
            );
            assert!(!details.contains("[100%]"), "{details}");
        }
        assert!(
            details.contains("The parser") && !details.contains("118f"),
            "{details}"
        );
        for row in rows {
            assert_eq!(row.key, "ship");
            assert_eq!(row.tap, Some(Tap("mission ship".into())));
            let cells: usize = row.left.iter().chain(&row.right).map(Piece::width).sum();
            let gap = 2 * usize::from(!row.left.is_empty() && !row.right.is_empty());
            assert!(usize::from(row.indent) + cells + gap <= usize::from(width));
        }
    }
    let mut home = many(50);
    let mut part = entered(&home, &pane);
    Part::go_to(&mut part, "m49", &home, &pane);
    assert_eq!(part.tiles(&home, &pane).at.as_deref(), Some("m49"));
    press_in(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(part.inspected(), Some("m49"));
    home.missions.pop();
    part.changed(&home, &pane);
    assert_eq!(part.inspected(), None);
    assert_eq!(part.tiles(&home, &pane).at.as_deref(), Some("m48"));
}

// [missions.list] [screen.tap]
#[test]
fn the_grid_heading_opens_the_archive_even_after_the_last_mission_stops() {
    let mut home = home();
    let pane = Cx {
        tiles: true,
        ..cx(40)
    };
    for _ in 0..2 {
        let mut part = entered(&home, &pane);
        if part.chosen().is_some() {
            assert_eq!(press_in(&mut part, &home, &pane, &[Code::Up]), Did::Done);
        }
        assert_eq!(part.tiles(&home, &pane).at, None);
        assert_eq!(press_in(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
        let grid = part.tiles(&home, &pane);
        assert_eq!(grid.at.as_deref(), Some("gone"));
        assert_eq!(grid.groups.last().unwrap().items, ["gone"]);
        assert!(
            grid.groups
                .last()
                .unwrap()
                .name
                .as_ref()
                .unwrap()
                .text()
                .contains("archived")
        );
        assert!(!part.open());
        assert_eq!(press_in(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
        assert_eq!(part.inspected(), Some("gone"));
        press_in(&mut part, &home, &pane, &[Code::Esc]);
        part.tap(&Tap("archived".into()), &home, &pane);
        assert!(
            part.tiles(&home, &pane)
                .groups
                .iter()
                .all(|g| g.items.iter().all(|id| id != "gone"))
        );
        home.missions.truncate(1);
    }
}

// [missions.chat] [screen.tap]
#[test]
fn only_the_open_mission_has_actions_and_a_keyboard_target_in_the_preview() {
    let home = home();
    let pane = Cx {
        tiles: true,
        ..cx(30)
    };
    let mut part = entered(&home, &pane);
    let preview = |part: &Missions| part.preview("ship", &home, &pane);
    assert!(!text(&preview(&part)).contains("Open chat"));
    let card = part.tile("ship", &home, &pane);
    assert_eq!(card.len(), 3);
    let tap = card[1].tap.clone().unwrap();
    assert_eq!(part.tap(&tap, &home, &pane), Did::Done);
    assert_eq!(part.inspected(), Some("ship"));
    assert_eq!(part.tile("ship", &home, &pane), card);
    let phone = Cx { width: 24, ..pane };
    let log = text(&part.preview("ship", &home, &phone));
    assert!(log.contains("Manager\n   Started w1 for the"), "{log}");
    let marked = |part: &Missions| {
        let rows = preview(part);
        let mut rows = rows.iter().filter(|r| r.marked);
        let chosen = rows.next().unwrap().clone();
        assert!(rows.next().is_none());
        chosen
    };
    assert!(marked(&part).text().contains("Open chat"));
    press_in(&mut part, &home, &pane, &[Code::Up]);
    assert_eq!(part.inspected(), Some("ship"));
    press_in(&mut part, &home, &pane, &[Code::Right, Code::Right]);
    let check = marked(&part);
    assert!(check.text().contains("Check now"));
    assert_eq!(
        asks(press_in(&mut part, &home, &pane, &[Code::Enter])),
        ("ship".into(), MissionAct::CheckNow)
    );
    press_in(&mut part, &home, &pane, &[Code::Down]);
    assert_eq!(marked(&part).tap, Some(Tap("open ship-w1".into())));
    assert_eq!(press_in(&mut part, &home, &pane, &[Code::Right]), Did::Done);
    press_in(&mut part, &home, &pane, &[Code::Down]);
    assert_eq!(
        press_in(&mut part, &home, &pane, &[Code::Enter]),
        open_session("ship-w1")
    );
    press_in(&mut part, &home, &pane, &[Code::Esc]);
    assert_eq!(part.inspected(), None);
    assert_eq!(part.chosen(), Some("ship"));
}

// [missions.chat] [screen.tap] [screen.guard]
#[test]
fn a_team_policy_preserves_inspection_and_stopping_without_restarting_work() {
    let mut home = home();
    let cx = tall(76, 5);
    let mut part = entered(&home, &cx);
    press(&mut part, &home, &[Code::Right, Code::Right, Code::Right]);
    assert_eq!(part.action, Action::Set(MissionAct::CheckNow));
    let old = part
        .lines(&home, &cx)
        .into_iter()
        .flat_map(|line| line.left)
        .find_map(|piece| match piece {
            Piece::Text { text, tap, .. } if text.trim() == "Check now" => tap,
            _ => None,
        })
        .unwrap();
    home.choices.connection_policy.connections_only = true;
    part.changed(&home, &cx);
    let shown = draw(&part, &home, 76);
    for words in ["Open chat", "Pause", "Archive"] {
        assert!(shown.contains(words), "{shown}");
    }
    assert!(!shown.contains("Check now"), "{shown}");
    assert_eq!(
        part.tap(&old, &home, &cx),
        Did::Done,
        "the old tap must not archive the mission"
    );
    assert_eq!(
        press(&mut part, &home, &[Code::Enter]),
        open_session("ship")
    );
    let pause = press(&mut part, &home, &[Code::Right, Code::Enter]);
    assert_eq!(asks(pause), ("ship".into(), MissionAct::Pause));
    home.missions[3].state = MissionState::Paused;
    part.changed(&home, &cx);
    let shown = draw(&part, &home, 40);
    assert!(
        shown.contains("Archive") && !shown.contains("Resume"),
        "{shown}"
    );
    assert_eq!(part.action, Action::Open);
}

// [missions.list] A worker's update does not settle another worker's
// problem. Put the plan with the evidence, above the original brief.
#[test]
fn mission_summary_shows_both_reports_and_the_managers_next_step() {
    let mut home = Home::empty();
    let mut row = mission("docs", "調査", MissionState::Resting);
    row.brief = "Long brief. ".repeat(500);
    row.next_check = Some(NOW + 120);
    row.status = "Investigating the build.".into();
    row.summary = serde_json::from_value(serde_json::json!({
        "activity":"manager_review",
        "latest":{"by":"w2","kind":"result","seq":7,"at":NOW - 60,"text":"Docs checked."},
        "earlier":{"by":"w1","kind":"problem","seq":5,"at":NOW - 600,"text":"See log entry 5."},
        "objectives":{"done":4,"remaining":2,"waiting":1,"uncertain":1,
            "step":{"key":"build","evidence":"Run 237.","next":"Read the build log.","unchanged":3,"changed_at":NOW-100}}
    }))
    .unwrap();
    home.missions.push(row);
    for width in [40, 60, 80] {
        let part = Missions::default();
        let compact = draw(&part, &home, width);
        assert!(
            compact.contains("follow-up") && compact.contains("w2 1m"),
            "{compact}"
        );
        let cue = if cx(width).narrow() {
            "+ problem"
        } else {
            "earlier problem"
        };
        assert!(compact.contains(cue), "{compact}");
        let preview = text(&part.preview("docs", &home, &beside(width, 50)));
        for expected in [
            "w2 result #7",
            "w1 problem #5",
            "See log entry 5.",
            "4 done",
            "2 left",
            "1 waiting",
            "1 to verify",
            "Evidence for build",
            "Run 237.",
            "Next for build",
            "Read the build log.",
            "3 manager checks",
        ] {
            assert!(preview.contains(expected), "{width} {expected}\n{preview}");
        }
        assert!(preview.find("Next for build") < preview.find("Long brief"));
        assert!(!preview.contains("needs you") && !preview.contains("blocked"));
    }
}

// [missions.list] A worker's report may be redacted, shortened or
// labeled differently in the summary. The log tab keeps the originals.
#[test]
fn mission_summary_keeps_diagnostics_out_of_the_recent_preview() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Check the docs", MissionState::Resting);
    row.status = "Checking the revision.".into();
    row.summary = serde_json::from_value(serde_json::json!({
        "latest":{"by":"w2","kind":"result","seq":8,"at":NOW - 20,"text":"Draft passed."},
        "earlier":{"by":"w1","kind":"problem","seq":6,"at":NOW - 60,"text":"See log entry 6."}
    }))
    .unwrap();
    row.log = vec![
        LogLine {
            at: NOW - 20,
            kind: LogKind::Result,
            by: "Worker 2".into(),
            text: "Draft passed.".into(),
        },
        LogLine {
            at: NOW - 60,
            kind: LogKind::Decision,
            by: "Manager".into(),
            text: "Start w3.".into(),
        },
        LogLine {
            at: NOW - 60,
            kind: LogKind::Problem,
            by: "Worker 1".into(),
            text: "Diagnostics in full.".into(),
        },
    ];
    home.missions.push(row);
    let row = &home.missions[0];
    for width in [40, 60, 80] {
        let shown = text(&Missions::default().details(row, &home, &cx(width)));
        assert_eq!(shown.matches("Draft passed.").count(), 1, "{shown}");
        assert!(
            shown.contains("Start w3.") && shown.contains("See log entry 6."),
            "{shown}"
        );
        assert!(!shown.contains("Diagnostics"), "{shown}");
    }
    assert!(row.log[2].text.contains("Diagnostics"));
}

// [missions.list] Copying a sample card must leave its reports with the original mission.
#[test]
fn mission_summary_keeps_demo_reports_with_their_mission() {
    let busy = crate::sample::busy();
    let rough = crate::sample::rough();
    assert_eq!(busy.missions.len(), rough.missions.len());
    for (original, example) in busy.missions.iter().zip(&rough.missions) {
        assert_eq!(example.id, original.id);
        if example.title != original.title {
            assert!(example.summary.is_empty(), "{}", example.title);
        } else {
            assert_eq!(example.summary, original.summary);
        }
    }

    let home = crate::sample::packed();
    assert!(home.missions[0].summary.is_empty());
    assert!(home.missions[2].summary.latest.is_some());
    let guides: Vec<_> = home
        .missions
        .iter()
        .filter(|m| m.id.starts_with("guide-"))
        .collect();
    assert_eq!(guides.len(), 13);
    for guide in guides {
        assert!(guide.summary.is_empty());
        assert!(guide.brief.starts_with(&guide.title));
        assert!(guide.log.is_empty());
        assert_eq!(list_status(guide, &cx(60)), guide.status);
    }
}

// [missions.list] [screen.rows] A timestamp alone should never push
// the next pair of missions off the screen. Keep it in the report.
#[test]
fn mission_summary_keeps_a_whole_update_when_only_the_age_would_wrap() {
    let home = crate::sample::busy();
    let mut issue = home.missions[2].clone();
    let mut cx = Cx {
        now: crate::sample::NOW,
        tiles: true,
        ..cx(47)
    };
    let compact = "w1 + problem · Six answered today, none left.";
    assert_eq!(list_status(&issue, &cx), compact);
    assert_eq!(card(&issue, &home, &cx).len(), 3);
    let detail = text(&Missions::default().preview(&issue.id, &home, &cx));
    assert!(detail.contains("w1 result #4 · 6h"), "{detail}");
    cx.width = 46;
    assert!(list_status(&issue, &cx).starts_with("w1 6h + problem"));
    let report = issue.summary.latest.as_mut().unwrap();
    report.text = "開発".repeat(7);
    cx.width = 45;
    assert_eq!(
        list_status(&issue, &cx),
        format!("w1 + problem · {}", "開発".repeat(7))
    );
    cx.width = 60;
    assert!(list_status(&issue, &cx).starts_with("w1 6h · earlier problem"));
}

// [missions.list] [missions.fuel] A card shows the result and flags the problem.
// Opening the mission shows both reports before the full usage history.
#[test]
fn mission_summary_keeps_both_reports_beside_the_fuel() {
    let home = crate::sample::busy();
    let issue = home.missions.iter().find(|m| m.id == "m2").unwrap();
    for width in [38, 40, 60, 80] {
        let cx = Cx {
            now: crate::sample::NOW,
            tiles: true,
            ..cx(width)
        };
        let part = Missions::default();
        let card = text(&part.tile(&issue.id, &home, &cx));
        for word in ["w1", "problem", "Six"] {
            assert!(card.contains(word), "{width} {word}: {card}");
        }
        assert!(!card.contains("46f") && !card.contains("46 fuel"), "{card}");
        let detail = text(&part.preview(&issue.id, &home, &cx));
        let result = detail.find("w1 result #4").unwrap();
        let problem = detail.find("w1 problem #3").unwrap();
        let usage = detail.find("46 fuel in 7 days").unwrap();
        assert!(result < problem && problem < usage, "{detail}");
        assert_eq!(detail.matches("Six answered today").count(), 1, "{detail}");
        assert_eq!(detail.matches("Six issues need").count(), 1, "{detail}");
        // Worker diagnostics belong in the log. The report has only a pointer.
        let activity = detail.split_once("Activity").unwrap().1;
        assert!(activity.contains("The first check timed out."), "{detail}");
    }
}

// [missions.list] The last accepted review cannot vouch for missing
// history. Keep the warning above the evidence, even in a narrow view.
#[test]
fn mission_summary_distinguishes_a_review_from_a_gap_in_history() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Check the guide", MissionState::Resting);
    row.status = "Checking the log.".into();
    row.summary = serde_json::from_value(serde_json::json!({
        "incomplete":true,
        "review":{"at":NOW-120,"seq":17,"read_through":15,"brief_revision":1,"headline":"Edition 3 passed."}
    })).unwrap();
    home.missions.push(row);
    // A feed change can mark the history incomplete while a previous
    // report and its log entry are cached in the open reader.
    let sample = &crate::sample::busy().missions[2];
    home.missions[0]
        .summary
        .latest
        .clone_from(&sample.summary.latest);
    home.missions[0].log.clone_from(&sample.log);
    for width in [40, 60, 80] {
        let part = Missions::default();
        let list = draw(&part, &home, width);
        assert!(list.contains("History incomplete"), "{width} {list}");
        let preview = text(&part.preview("docs", &home, &beside(width, 50)));
        let words = preview.split_whitespace().collect::<Vec<_>>().join(" ");
        for expected in [
            "History incomplete.",
            "Manager review #17",
            "read through #15",
            "Last reviewed status",
            "Edition 3 passed.",
        ] {
            assert!(words.contains(expected), "{width} {expected}\n{preview}");
        }
        assert!(words.find("History incomplete") < words.find("Manager review"));
        assert!(!words.contains("Six answered today"), "{words}");
    }
}

#[test]
fn mission_summary_keeps_a_question_visible_after_a_report_pause() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Docs", MissionState::Paused);
    row.report_pause = Some(ReportPause::Resume { revision: 9 });
    home.missions.push(row);
    let mut need = crate::sample::busy().needs.remove(0);
    need.kind = NeedKind::Question;
    need.mission = Some("docs".into());
    home.needs.push(need);
    for width in [40, 60, 80] {
        let screen = draw(&Missions::default(), &home, width);
        assert!(
            screen.contains("needs you") && screen.contains("report"),
            "{screen}"
        );
        assert_eq!(sign(&home.missions[0], &home), queue::sign(&home.needs[0]));
        let actions: Vec<_> = Action::available(&home.missions[0], &home, NOW).collect();
        assert!(!actions.contains(&Action::Set(MissionAct::Resume)));
        assert!(actions.contains(&Action::Set(MissionAct::ResumeAfterReport { revision: 9 })));
        assert!(!home.missions.iter().any(active));
    }
    home.needs.clear();
    assert!(!draw(&Missions::default(), &home, 40).contains("needs you"));
}

// [missions.list] Results inform the row without replacing the manager's report or controls.
#[test]
fn mission_summary_tracks_the_latest_report_in_both_layouts() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Docs", MissionState::Resting);
    row.status = "Try again tomorrow.".into();
    row.next_check = Some(NOW + 3_600);
    let mut data = serde_json::to_value(&row).unwrap();
    data["summary"] = serde_json::json!({
        "activity": "landing",
        "latest":{"by":"w1", "kind":"result", "seq":5, "at":NOW - 60, "text":"Uploaded the guide."}
    });
    home.missions.push(serde_json::from_value(data).unwrap());
    for width in [40, 60, 80] {
        for tiles in [false, true] {
            let pane = Cx {
                tiles,
                ..tall(width, 40)
            };
            let part = Missions::default();
            let lines = if tiles {
                part.tile("docs", &home, &pane)
            } else {
                part.lines(&home, &pane)
            };
            let screen = text(&lines);
            assert!(
                screen.contains("landing") && screen.contains("Uploaded"),
                "{screen}"
            );
            assert!(
                screen.contains("w1 1m") && !screen.contains("tomorrow"),
                "{screen}"
            );
        }
        let preview = text(&Missions::default().preview("docs", &home, &beside(width, 50)));
        assert!(
            preview.contains("Uploaded")
                && preview.contains("Status without this report")
                && preview.contains("tomorrow")
                && preview.contains("#5"),
            "{preview}"
        );
    }
    for state in [
        MissionState::NeedsYou,
        MissionState::WaitingForUsage { until: None },
        MissionState::Paused,
    ] {
        home.missions[0].state = state;
        let screen = draw(&Missions::default(), &home, 80);
        assert!(
            screen.contains("tomorrow") && !screen.contains("Uploaded"),
            "{screen}"
        );
    }
    home.missions[0].state = MissionState::Resting;
    home.missions[0].checks = Some(vapor_proto::missions::Checks {
        required: vec![vapor_proto::verification::Requirement {
            id: "upload".into(),
            digest: "a".repeat(64),
        }],
        problem: Some("Replay failed.".into()),
    });
    let screen = draw(&Missions::default(), &home, 80);
    assert!(
        screen.contains("Replay failed") && !screen.contains("Uploaded"),
        "{screen}"
    );
    home.missions[0] = row;
    home.missions[0].state = MissionState::Done;
    for width in [40, 60, 80] {
        let screen = draw(&Missions::default(), &home, width);
        assert!(screen.contains("checking"), "{screen}");
    }
    // Older records can lack a stop policy. The next check, if any,
    // tells us whether the daemon still plans to run.
    home.missions[0].next_check = None;
    assert!(!home.missions.iter().any(active));
    assert!(heading(&home, 80).contains("1 complete"));
    let screen = draw(&Missions::default(), &home, 80);
    assert!(
        screen.contains("complete") && !screen.contains("checking"),
        "{screen}"
    );
    assert!(!Action::of(&home.missions[0]).contains(&Action::Set(MissionAct::CheckNow)));
}

// [missions.list] [missions.stop] The activity is only a hint between
// turns. It cannot hide a pause, a request, or the end of the schedule.
#[test]
fn mission_summary_in_session_details_keeps_the_actual_state() {
    let cx = cx(80);
    let status = |m: &Mission, home: &Home| session_status(m, request(m, home).is_some(), &cx);
    let mut home = Home::empty();
    let mut row = mission("docs", "Docs", MissionState::Resting);
    row.next_check = Some(NOW + 600);
    for (activity, label) in [
        (None, "resting"),
        (Some(MissionActivity::Scheduled), "scheduled"),
        (Some(MissionActivity::ManagerReview), "manager follow-up"),
        (Some(MissionActivity::Landing), "landing"),
    ] {
        row.summary.activity = activity;
        assert_eq!(status(&row, &home), format!("{label} · check in 10m"));
    }
    row.state = MissionState::Working;
    assert!(status(&row, &home).starts_with("working"));
    row.state = MissionState::NeedsYou;
    assert!(status(&row, &home).starts_with("active, needs you"));
    row.state = MissionState::Done;
    assert_eq!(status(&row, &home), "done, still checking · check in 10m");
    row.next_check = None;
    assert_eq!(status(&row, &home), "brief complete");
    row.state = MissionState::Paused;
    row.report_pause = Some(ReportPause::Resume { revision: 9 });
    assert_eq!(status(&row, &home), "paused at report time");
    row.report_pause = Some(ReportPause::Limited);
    assert_eq!(
        status(&row, &home),
        "paused at report time, stop limit reached"
    );
    let mut need = crate::sample::busy().needs.remove(0);
    need.mission = Some(row.id.clone());
    need.kind = NeedKind::Question;
    home.needs.push(need);
    assert!(status(&row, &home).ends_with("needs you"));
    row.failed = true;
    assert_eq!(status(&row, &home), "failed, needs you");
    row.state = MissionState::Archived;
    assert_eq!(status(&row, &home), "archived");
}

// [missions.list] [missions.any-client] [missions.recover]
// A new result must leave an operational warning visible on the row.
#[test]
fn mission_summary_prioritizes_a_warning_in_both_layouts() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Docs", MissionState::Resting);
    row.next_check = Some(NOW + 3_600);
    row.status = "A weaker model had room.".into();
    let mut data = serde_json::to_value(row).unwrap();
    data["summary"] = serde_json::json!({
        "status_first": true,
        "latest":{"by":"w1", "kind":"result", "seq":5, "at":NOW - 60, "text":"Uploaded the guide."}
    });
    home.missions.push(serde_json::from_value(data).unwrap());
    let part = Missions::default();
    for state in [
        MissionState::Resting,
        MissionState::Working,
        MissionState::Done,
    ] {
        home.missions[0].state = state;
        for width in [40, 60, 80] {
            for tiles in [false, true] {
                let pane = Cx {
                    tiles,
                    ..tall(width, 40)
                };
                let lines = if tiles {
                    part.tile("docs", &home, &pane)
                } else {
                    part.lines(&home, &pane)
                };
                let screen = text(&lines);
                assert!(
                    screen.contains("weaker") && !screen.contains("Uploaded"),
                    "{screen}"
                );
            }
            let preview = text(&part.preview("docs", &home, &beside(width, 50)));
            assert!(
                preview.contains("Uploaded") && preview.contains("weaker"),
                "{preview}"
            );
            assert!(
                preview.find("weaker") < preview.find("Uploaded"),
                "{preview}"
            );
        }
    }
}

// [missions.list] A completed brief that still checks can get a fresh result.
#[test]
fn mission_summary_follows_a_completed_brief_until_checks_stop() {
    let mut home = Home::empty();
    let mut row = mission("docs", "Docs", MissionState::Done);
    row.next_check = Some(NOW + 3_600);
    row.status = "Old report.".into();
    let mut data = serde_json::to_value(row).unwrap();
    data["summary"] = serde_json::json!({
        "latest":{"by":"w1", "kind":"result", "seq":5, "at":NOW - 60, "text":"Uploaded the guide."}
    });
    home.missions.push(serde_json::from_value(data).unwrap());
    for width in [40, 60, 80] {
        let screen = draw(&Missions::default(), &home, width);
        assert!(
            screen.contains("checking") && screen.contains("Uploaded"),
            "{screen}"
        );
    }
    home.missions[0].next_check = None;
    let screen = draw(&Missions::default(), &home, 80);
    assert!(
        screen.contains("Old report") && !screen.contains("Uploaded"),
        "{screen}"
    );
}

// [missions.list] [screen.tap] The report never becomes a command.
// After a reorder or a manager acknowledgement, taps still name the mission.
#[test]
fn mission_summary_follows_the_row_through_a_reorder_and_acknowledgement() {
    for width in [40, 60, 80] {
        let mut home = Home::empty();
        let mut docs = mission("docs", "Docs", MissionState::Resting);
        docs.next_check = Some(NOW + 300);
        docs.summary.latest = Some(MissionReport {
            by: "w1".into(),
            at: NOW,
            kind: EntryKind::Result,
            seq: 4,
            text: "Uploaded.".into(),
        });
        home.missions.push(docs);
        let pane = tall(width, 40);
        let mut part = Missions::default();
        let rows = part.lines(&home, &pane);
        let update = rows
            .iter()
            .find(|row| row.text().contains("Uploaded"))
            .unwrap();
        let tap = update.tap.clone().unwrap();
        assert_eq!(tap, Tap("mission docs".into()));
        home.missions
            .push(mission("build", "Build", MissionState::Working));
        home.missions[0].summary.latest = None;
        home.missions[0].status = "Verified the upload.".into();
        part.changed(&home, &pane);
        assert_eq!(part.tap(&tap, &home, &pane), Did::Done);
        assert_eq!(part.chosen(), Some("docs"));
        let screen = draw(&part, &home, width);
        assert!(
            screen.contains("Verified") && !screen.contains("Uploaded."),
            "{screen}"
        );
        press_in(&mut part, &home, &pane, &[Code::Esc]);
        assert_eq!(part.chosen(), Some("docs"));
    }
}

// [missions.wait] [missions.stop]
#[test]
fn a_saved_timer_is_not_a_promised_check_after_a_pause() {
    let mut item = mission("work", "Fix tests", MissionState::Paused);
    item.next_check = Some(NOW + 3600);
    for state in [
        MissionState::Paused,
        MissionState::Archived,
        MissionState::WaitingForUsage {
            until: Some(NOW + 9000),
        },
    ] {
        item.state = state;
        assert_eq!(check(&item, &cx(60)), None);
    }
    for state in [
        MissionState::Working,
        MissionState::Resting,
        MissionState::Done,
    ] {
        item.state = state;
        assert!(check(&item, &cx(60)).is_some());
    }
}

// [missions.reserve] Live workers remain visible when unused offers expire.
#[test]
fn a_running_batch_and_its_remaining_assignments_have_separate_counts() {
    let mut m = mission("study", "Study", MissionState::Working);
    m.summary.scalable = Some(Scaling::Working {
        by: ScaleBy::Parallel,
        worker: 11,
        running: 6,
        offered: 2,
        until: Some(NOW + 60),
    });
    for (time, pending) in [(NOW, true), (NOW + 60, false)] {
        let text = progress_lines(&m.summary, time).join(" ");
        assert!(text.contains("6 workers"));
        assert_eq!(text.contains("2 more tasks"), pending);
    }
    m.summary.scalable = Some(Scaling::Offered {
        by: ScaleBy::Parallel,
        until: NOW + 600,
        count: 4,
    });
    let text = progress_lines(&m.summary, NOW).join(" ");
    assert!(text.contains("4 independent tasks") && text.contains("10m"));
}

// [missions.reserve] A reason accompanies a current offer only. A client
// that doesn't recognize a reason can still show a valid set of counts.
#[test]
fn offer_explanations_expire_and_old_replies_still_read() {
    use vapor_proto::missions::{MissionSummary, ScaleWait};
    let read = |v| serde_json::from_value::<MissionSummary>(v).unwrap();
    let mut old = serde_json::json!({"scalable":{"state":"offered","until":NOW+60,"by":"earlier"}});
    let old_offer = read(old.clone());
    assert!(matches!(
        old_offer.scalable,
        Some(Scaling::Offered { count: 1, .. })
    ));
    for (why, phrase) in [
        (ScaleWait::Machine, "CPU"),
        (ScaleWait::Slot, "slots"),
        (ScaleWait::Reserved, "earlier starts"),
        (ScaleWait::Login, "eligible login"),
        (ScaleWait::Forecast, "forecast"),
        (ScaleWait::Mission, "checkout"),
        (ScaleWait::OtherMission, "next turn"),
        (ScaleWait::Regular, "priority"),
        (ScaleWait::Settings, "Settings"),
    ] {
        old["scale_wait"] = serde_json::json!(why);
        let shown = read(old.clone());
        assert_eq!(shown.scale_wait, Some(why));
        assert!(progress_lines(&shown, NOW).join(" ").contains(phrase));
        assert!(!progress_lines(&shown, NOW + 60).join(" ").contains(phrase));
    }
    old["scale_wait"] = serde_json::json!("unknown");
    assert_eq!(read(old.clone()), old_offer);
    old["scalable"]["count"] = serde_json::json!(0);
    assert!(read(old).is_empty());
    let prior =
        read(serde_json::json!({"scalable":{"state":"working","by":"parallel","worker":1}}));
    assert!(matches!(
        prior.scalable,
        Some(Scaling::Working {
            running: 1,
            offered: 0,
            until: None,
            ..
        })
    ));
}

// [missions.stop] [screen.widths]
#[test]
fn urgent_findings_stay_visible_between_reports_without_hiding_problems() {
    for width in [40, 60, 80] {
        let mut home = Home::empty();
        let mut desk = mission("desk", "Review uploads", MissionState::Resting);
        desk.status = "The daily checks finished.".into();
        desk.findings = vec![vapor_proto::home::FindingLine {
            text: "Current findings · 4 unassigned · 4 P1 pending".into(),
            repair_status: Some("4 P1 unassigned".into()),
            mission: None,
        }];
        home.missions.push(desk);
        let cx = tall(width, 30);
        let part = entered(&home, &cx);
        let visible = text(&part.tile("desk", &home, &cx));
        assert!(visible.contains("4 P1 unassigned"), "{width} {visible}");
        assert!(list_status(&home.missions[0], &cx).contains("daily checks"));
        #[cfg(feature = "desktop")]
        for connected in [true, false] {
            let rows = overview(vec![&home.missions[0]], &home, &cx, connected);
            assert!(rows[0].1.contains("4 P1 unassigned"));
            assert!(!rows[0].2.contains("unassigned"));
            assert!(rows[0].2.contains("daily checks"));
            assert!(!desktop_status(&home.missions[0], &home, &cx, true).contains("unassigned"));
        }
        home.missions[0].state = MissionState::Done;
        home.missions[0].next_check = Some(cx.now + 3600);
        assert!(list_status(&home.missions[0], &cx).contains("4 P1 unassigned"));
        home.missions[0].next_check = None;
        assert_eq!(
            list_status(&home.missions[0], &cx),
            home.missions[0].findings[0].text
        );
        home.missions[0].state = MissionState::Working;
        home.missions[0].summary.incomplete = true;
        assert!(list_status(&home.missions[0], &cx).contains("incomplete"));
        home.missions[0].summary.incomplete = false;
        home.missions[0].findings[0].repair_status = None;
        assert!(!list_status(&home.missions[0], &cx).contains("unassigned"));
    }
}
