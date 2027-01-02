// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::layout::{Scroll, Stack};
use crate::sample::{NOW, busy, evening};
use proptest::prelude::*;
use vapor_proto::home::{Curve, MissionState, Uses};
use vapor_proto::settings::{Quality, Setting};

/// A pane with a row for each login of the busy day and one for the settings, and no more. A
/// narrow one has the least curve above them.
fn cx(width: u16) -> Cx {
    let curve = if width < WIDE { 3 } else { 0 };
    Cx {
        width,
        rows: 20,
        focused: true,
        now: NOW,
        utc_offset: 0,
        pictures: false,
        room: Some(9 + curve),
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
    }
}

/// A pane with this many rows for the logins, beside a preview.
fn tall(width: u16, room: u16) -> Cx {
    Cx {
        room: Some(room),
        tall: true,
        tiles: true,
        beside: Some((60, 60)),
        ..cx(width)
    }
}

fn text(lines: &[Line]) -> String {
    let rows = lines.iter().map(|line| {
        let mark = if line.marked { ">" } else { " " };
        let text = format!("{mark}{}{}", " ".repeat(line.indent.into()), line.text());
        text.trim_end().to_owned()
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn press(part: &mut Usage, home: &Home, cx: &Cx, codes: &[Code]) -> Did {
    let mut did = Did::Done;
    for code in codes {
        did = part.key(Key::plain(*code), home, cx);
    }
    did
}

/// The busy day with one login of Claude, which these tests change.
fn one(change: impl FnOnce(&mut Login)) -> Home {
    let mut home = busy();
    home.usage.logins.retain(|login| login.id == "claude-b");
    home.usage.curve = None;
    let login = &mut home.usage.logins[0];
    // Only the day is left of it.
    login.week = None;
    change(login);
    home
}

/// What the pills say, and which of them is filled.
fn pills(part: &Usage, home: &Home, cx: &Cx) -> Vec<String> {
    let lines = part.lines(home, cx);
    let login = |line: &&Line| line.key != "last";
    let pieces = lines.iter().filter(login).flat_map(|line| &line.left);
    let pill = |piece: &Piece| match piece {
        Piece::Text {
            text,
            tone,
            tap: Some(tap),
        } if tap.0.starts_with("pill") => {
            let on = if *tone == Tone::On { ">" } else { "" };
            Some(format!("{on}{}", text.trim()))
        }
        _ => None,
    };
    pieces.filter_map(pill).collect()
}

fn asks(did: Did) -> HomeRequest {
    match did {
        Did::And(Then::Ask(request)) => request,
        other => panic!("{other:?}"),
    }
}

fn act(did: Did) -> LoginAct {
    match asks(did) {
        HomeRequest::Login { id, act } if id == "claude-b" => act,
        other => panic!("{other:?}"),
    }
}

fn has_word(line: &Line, tone: Tone, word: &str) -> bool {
    line.left.iter().chain(&line.right).any(|piece| {
        matches!(piece, Piece::Text { tone: actual, text, .. }
            if *actual == tone && text.trim() == word)
    })
}

// [usage.login] Open sessions include idle ones, and one session can have several agents.
#[test]
fn agents_count_the_work_in_a_login_even_when_the_session_count_stays_the_same() {
    let mut home = one(|login| login.sessions = 2);
    let mut part = Usage::default();
    part.enter(From::Above, &home, &tall(50, 20));
    for (n, label) in [(4, "4 agents"), (1, "1 agent"), (0, "0 agents")] {
        home.usage.logins[0].agents = Some(n);
        let pane = tall(50, 20);
        part.changed(&home, &pane);
        let rows = part.lines(&home, &pane);
        assert!(rows[0].text().ends_with("Agents"), "{}", text(&rows));
        assert!(
            rows[1].text().ends_with(&format!(" {n}")),
            "{}",
            text(&rows)
        );
        let low = text(&part.lines(&home, &tall(40, 1)));
        assert!(low.contains(label), "{low}");
        assert!(foot(&part, &home, 100).contains(label));
        let details = text(&part.preview("claude-b", &home, &pane));
        assert!(
            details.contains(label) && details.contains("2 open sessions"),
            "{details}"
        );
    }
    let mut grouped = drained();
    grouped.usage.logins[1].agents = Some(3);
    grouped.usage.logins[2].agents = Some(2);
    let rows = Usage::default().lines(&grouped, &tall(48, 20));
    let shared = rows.iter().find(|r| r.text().contains("2×0")).unwrap();
    assert!(shared.text().ends_with(" 5"), "{}", text(&rows));
}

// [usage.login] A daemon without agent counts reports all open sessions, even idle ones.
#[test]
fn an_older_daemon_keeps_session_labels_in_the_table_and_details() {
    let mut part = Usage::default();
    let pane = tall(50, 20);
    for (n, label) in [(1, "1 session"), (2, "2 sessions")] {
        let home = one(|login| {
            login.agents = None;
            login.sessions = n;
            login.speed = Some(0);
        });
        part.enter(From::Above, &home, &pane);
        let rows = part.lines(&home, &pane);
        assert!(rows[0].text().ends_with("Sessions"), "{}", text(&rows));
        assert!(
            rows[1].text().ends_with(&format!(" {n}")),
            "{}",
            text(&rows)
        );
        for shown in [
            text(&part.lines(&home, &tall(40, 1))),
            foot(&part, &home, 100),
            text(&part.preview("claude-b", &home, &pane)),
        ] {
            assert!(shown.contains(label) && !shown.contains("agent"), "{shown}");
        }
    }
    // A partial snapshot must not mix agents and sessions in one subtotal.
    let mut home = drained();
    home.usage.curve = None;
    home.usage.logins[1].agents = Some(8);
    home.usage.logins[1].sessions = 2;
    home.usage.logins[2].agents = None;
    home.usage.logins[2].sessions = 1;
    let rows = Usage::default().lines(&home, &pane);
    assert!(rows[0].text().ends_with("Sessions"), "{}", text(&rows));
    let shared = rows.iter().find(|r| r.text().contains("2×0")).unwrap();
    assert!(shared.text().ends_with(" 3"), "{}", text(&rows));
}

// [usage.login] A rate can appear between two readings without changing the
// meaning or position of the count.
#[test]
fn agent_counts_keep_their_column_as_rates_change() {
    let mut home = one(|_| {});
    let part = Usage::default();
    for width in [34, 40, 48, 50, 60, 80] {
        let mut positions = Vec::new();
        for (n, speed) in [
            (32, Some(50)),
            (1, None),
            (2, Some(0)),
            (0, Some(20)),
            (0, None),
        ] {
            let login = &mut home.usage.logins[0];
            (login.agents, login.speed) = (Some(n), speed);
            let rows = part.lines(&home, &tall(width, 20));
            let header = &rows[0];
            let line = &rows[1];
            assert!(header.text().contains("Agents"), "{}", text(&rows));
            assert!(header.tap.is_none() && !header.marked);
            assert_eq!(line.key, "claude-b");
            assert!(line.text().contains("[43%]"), "{}", line.text());
            let tone = if n == 0 { Tone::Dim } else { Tone::Text };
            assert!(has_word(line, tone, &n.to_string()), "{}", line.text());
            assert!(!line.text().contains("live") && !line.text().contains("ready"));
            let cells = |line: &Line| line.left.iter().map(Piece::width).sum::<usize>();
            assert_eq!(cells(header), cells(line));
            positions.push(cells(line));
            if width >= 48 {
                // A column without a single rate has no name either.
                let rated = speed.unwrap_or(0) > 0;
                assert_eq!(header.text().contains("Rate"), rated);
                assert_eq!(line.text().contains("%/h"), rated);
                if let Some(speed @ 1..) = speed {
                    assert!(has_word(line, Tone::Quiet, &rate(speed)));
                }
            }
        }
        assert!(positions.windows(2).all(|pair| pair[0] == pair[1]));
    }
}

// [usage.login] Test the cells between the terminal margins, including the
// narrowest pane that can show Usage on its own.
#[test]
fn agent_labels_fit_between_the_margins() {
    let mut home = busy();
    home.usage.curve = None;
    home.usage.logins[0].agents = Some(32);
    for cols in [50, 27, 28, 29, 30, 34, 40, 60, 80] {
        let width = crate::layout::Margins::of(cols).width;
        for room in [9, 12] {
            let lines = Usage::default().lines(&home, &tall(width, room));
            let header = lines[0].text();
            let row = lines
                .iter()
                .find(|line| line.key == "codex-a")
                .unwrap()
                .text();
            let labeled = header.contains("Agents") && row.ends_with(" 32");
            assert!(
                labeled || row.ends_with("32 agents"),
                "{cols}: {header}\n{row}"
            );
            if cols >= 50 && room == 12 {
                assert!(
                    header.contains("Rate") && row.contains("4%/h"),
                    "{cols}: {header}\n{row}"
                );
            }
        }
    }
}

// [usage.login] A long count or a group of ten empty logins must not
// hide the counts of the other logins.
#[test]
fn wide_values_keep_their_agent_labels_on_a_phone() {
    let mut home = busy();
    home.usage.curve = None;
    home.usage.logins.truncate(4);
    let empty = home.usage.logins[3].clone();
    home.usage.logins.resize(13, empty);
    for agents in [32, 100, u32::MAX] {
        home.usage.logins[0].agents = Some(agents);
        for cols in 27..=40 {
            let width = crate::layout::Margins::of(cols).width;
            for room in [5, 10] {
                let lines = Usage::default().lines(&home, &tall(width, room));
                let header = lines[0].text().contains("Agents");
                let rows = lines
                    .iter()
                    .filter(|l| !l.key.is_empty() && l.key != "last");
                let rows: Vec<_> = rows.collect();
                assert_eq!(rows.len(), 4);
                for (line, n) in rows.iter().zip([agents, 1, 0, 0]) {
                    let suffix = match (header, n) {
                        (true, _) => format!(" {n}"),
                        (_, 1) => "1 agent".into(),
                        _ => format!("{n} agents"),
                    };
                    assert!(line.text().ends_with(&suffix), "{cols}: {}", line.text());
                    let cells: usize = line.left.iter().map(Piece::width).sum();
                    assert!(cells <= usize::from(width), "{cols}: {}", line.text());
                }
            }
        }
    }
}

// [usage.login] [screen.foot]
#[test]
fn counts_stay_labeled_without_room_for_a_heading() {
    for (n, label) in [(1, "1 agent"), (32, "32 agents")] {
        let home = one(|login| login.agents = Some(n));
        let pane = tall(50, 1);
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        let rows = part.lines(&home, &pane);
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].marked && rows[0].text().contains(label),
            "{}",
            text(&rows)
        );
        assert!(foot(&part, &home, 100).contains(label));
        assert!(text(&part.preview("claude-b", &home, &pane)).contains(label));
    }
}

// [usage.login] Opening a login and going back must preserve the selection,
// even after an implausible measurement and a change of size.
#[test]
fn an_interrupted_reading_keeps_the_login_and_count() {
    let mut home = one(|login| {
        login.agents = Some(32);
        login.speed = Some(u32::MAX);
    });
    assert_eq!(rate(u32::MAX), "429496730%/h");
    let mut part = Usage::default();
    let wide = tall(76, 10);
    part.enter(From::Above, &home, &wide);
    let rows = part.lines(&home, &wide);
    let login = rows.iter().find(|line| line.marked).unwrap();
    assert!(login.text().ends_with(" 32"));
    part.tap(login.tap.as_ref().unwrap(), &home, &wide);
    home.usage.logins[0].speed = None;
    part.changed(&home, &wide);
    press(&mut part, &home, &wide, &[Code::Esc]);
    for width in [30, 34, 40, 50, 76] {
        let rows = part.lines(&home, &tall(width, 1));
        let row = rows.iter().find(|line| line.marked).unwrap();
        assert_eq!(row.key, "claude-b");
        assert!(row.text().contains("32 agents"), "{width}: {}", row.text());
        assert!(!row.text().contains("%/h"));
    }
}

// [usage.login] A reset matters most to a login that waits for it.
#[test]
fn an_empty_login_promotes_its_reset_time() {
    let ahead = |points: [u16; 3]| Curve {
        refills: Vec::new(),
        read: NOW,
        step: HOUR,
        past: vec![430],
        ahead: points.into(),
    };
    for (left, state, week, tone, words) in [
        (
            43,
            LoginState::Ready,
            ahead([429, 428, 427]),
            Tone::Quiet,
            "resets Mon",
        ),
        (
            43,
            LoginState::Ready,
            ahead([200, 100, 0]),
            Tone::Text,
            "empty ~6pm",
        ),
        (
            0,
            LoginState::Empty,
            ahead([0; 3]),
            Tone::Text,
            "ready Mon 1pm",
        ),
    ] {
        let mut home = one(|_| {});
        let login = &mut home.usage.logins[0];
        (login.windows[0].left, login.state) = (left, state);
        login.week = Some(week);
        let rows = Usage::default().lines(&home, &tall(50, 20));
        let row = rows.iter().find(|r| r.key == "claude-b").unwrap();
        assert!(has_word(row, tone, words), "{}", row.text());
    }
}

// [usage.login]
#[test]
fn every_login_says_what_is_left_and_its_speed_or_why_nothing_can_use_it() {
    let (mut part, mut home) = (Usage::default(), busy());
    home.usage.curve = None;
    let pane = tall(50, 10);
    part.enter(From::Above, &home, &pane);
    // The words take the place of percentages, and the bar keeps the number for a screen reader.
    assert_eq!(
        text(&part.lines(&home, &pane)),
        " Login                                  Rate Agents
>Cdx coa [59%] empty ~Fri 4pm    4%/h      4
     cob [39%] resets Sun        1%/h      1
     coc [88%] sign in                     0
     cod [0%] ready Sun 1pm               0
 Cld clb [43%] empty ~Fri 3pm    3%/h      5
     cla [71%] resets Mon       <1%/h      1
     clc [0%] ready Tue 11pm              0
 Agy ant [87%] standby                     0
  Add a login…    F4 Settings"
    );
    // On a phone, the event keeps its name and the rate still fits beside Agents.
    let phone = text(&part.lines(&home, &tall(37, 10)));
    assert_eq!(
        phone,
        " Login                     Rate Agents
>Cdx coa [59%] empty Fri  4%/h      4
     cob [39%] reset Sun  1%/h      1
     coc [88%] sign in              0
     cod [0%] ready Sun            0
 Cld clb [43%] empty Fri  3%/h      5
     cla [71%] reset Mon <1%/h      1
     clc [0%] ready Tue            0
 Agy ant [87%] standby              0
  Add a login…    F4 Settings"
    );
}

/// The curves in these rows, of the whole list or of a login.
fn curves(lines: &[Line]) -> usize {
    let pieces = lines
        .iter()
        .flat_map(|line| line.left.iter().chain(&line.right));
    pieces.filter(|p| matches!(p, Piece::Curve(_))).count()
}

/// The logins in these rows by name, and what the other rows say.
fn names(lines: &[Line]) -> String {
    let rows = lines
        .iter()
        .filter(|line| line.stick != crate::view::Stick::Heading)
        .map(|line| {
            let mark = if line.marked { ">" } else { "" };
            let name = match line.key.rsplit_once('-') {
                Some((_, name)) if !line.text().contains("↳") => name.to_owned(),
                Some(_) => "5h".into(),
                None => line.text().trim().to_owned(),
            };
            format!("{mark}{name}")
        });
    rows.collect::<Vec<_>>().join(", ")
}

/// The panel while the highlight is on no login of the list.
fn idle() -> Usage {
    Usage {
        at: Row::Login("gone".into()),
        ..Usage::default()
    }
}

// [usage.login]
#[test]
fn a_low_pane_shows_the_logins_that_matter_most_and_how_many_more_there_are() {
    let (mut part, mut home) = (Usage::default(), crate::sample::nine());
    home.usage.curve = None;
    let pane = |room| Cx {
        room: Some(room),
        ..cx(48)
    };
    let shown = |part: &Usage, room| names(&part.lines(&home, &pane(room)));
    // One for each client, then what stands under these, another one in use, the next one, and
    // one to sign in.
    for (room, logins) in [
        (0, ""),
        (1, ""),
        (2, "alex, ↓ 8 more"),
        (3, "alex, ana, ↓ 7 more"),
        (4, "alex, ana, mia, ↓ 6 more"),
        (5, "alex, ana, 5h, mia, ↓ 6 more"),
        (6, "alex, ana, 5h, ben, mia, ↓ 5 more"),
        (7, "alex, kim, ana, 5h, ben, mia, ↓ 4 more"),
        (8, "alex, kim, ana, 5h, ben, joe, mia, ↓ 3 more"),
        (9, "alex, kim, sam, ana, 5h, ben, joe, mia, noa"),
        (
            10,
            "alex, kim, sam, ana, 5h, ben, joe, mia, noa, Add a login…    F4 Settings",
        ),
    ] {
        assert_eq!(shown(&idle(), room), logins, "{room}");
    }
    // Headings of three rows stand only where all of them have room.
    let least = |tall| Cx {
        room: None,
        tall,
        ..cx(48)
    };
    let rows = [false, true].map(|tall| part.lines(&home, &least(tall)).len());
    assert_eq!(rows, [0, 11]);

    // The last row has the highlight like the others, and Enter there shows the rest.
    let low = pane(4);
    let all = "alex, >kim, sam, ana, 5h, ben, joe, mia, noa, , Add a login…    F4 Settings";
    part.enter(From::Above, &home, &low);
    press(&mut part, &home, &low, &[Code::Down; 3]);
    assert_eq!(shown(&part, 4), "alex, ana, mia, >↓ 6 more");
    assert_eq!(press(&mut part, &home, &low, &[Code::Down]), Did::Pass);
    // The last row of the screen says which ones, as far as it has room.
    let foot = |width| {
        let Foot { left, right } = part.foot(&home, &low);
        crate::fit::line(left, right, width).text()
    };
    assert_eq!(
        foot(110),
        "Cdx·ben 64% · Cld·kim 100% · Cdx·joe sign in · Agy·noa standby · Cld·sam empty \
         · Cld·lee empty  Enter show all"
    );
    assert_eq!(foot(50), "Cdx·ben 64% · Cld·kim 100%  ↵ show all");
    press(&mut part, &home, &low, &[Code::Enter]);
    assert_eq!((shown(&part, 4).as_str(), part.open()), (all, true));
    // A login that was opened from the whole list goes back to it.
    for back in [Code::Esc, Code::Left] {
        press(&mut part, &home, &low, &[Code::Enter]);
        assert!(!pills(&part, &home, &low).is_empty());
        press(&mut part, &home, &low, &[back]);
        assert_eq!((shown(&part, 4).as_str(), part.open()), (all, true));
    }
    // The highlighted one stays when the list closes.
    press(&mut part, &home, &low, &[Code::Esc]);
    assert_eq!(shown(&part, 4), "alex, >kim, ana, ↓ 6 more");
    // One that was opened from there goes back there, and the next one, in the whole list by
    // then, to that.
    press(&mut part, &home, &low, &[Code::Up, Code::Enter, Code::Esc]);
    assert_eq!(shown(&part, 4), ">alex, ana, mia, ↓ 6 more");
    let next = [Code::Enter, Code::Down, Code::Enter, Code::Esc];
    press(&mut part, &home, &low, &next);
    assert_eq!((shown(&part, 4).as_str(), part.open()), (all, true));
    press(&mut part, &home, &low, &[Code::Esc]);
    assert_eq!(shown(&part, 4), "alex, >kim, ana, ↓ 6 more");
    assert_eq!(shown(&part, 1), ">kim");
    press(&mut part, &home, &low, &[Code::Up]);
    assert_eq!(shown(&part, 4), ">alex, ana, mia, ↓ 6 more");
    // The heading shows the rest too, while there is one.
    let tap = |part: &Usage, room| part.head(&home, &pane(room)).unwrap().tap;
    assert_eq!(tap(&part, 10), None);
    let more = tap(&part, 4).unwrap();
    part.tap(&more, &home, &low);
    assert_eq!((shown(&part, 4).as_str(), part.open()), (all, true));
    assert_eq!(tap(&part, 4), Some(Tap("close".into())));

    // Where only the row that adds a login has no room, it comes with the highlight.
    part.close();
    part.enter(From::Below, &home, &pane(9));
    let last = "alex, kim, sam, ana, ben, joe, mia, noa, >Add a login…    F4 Settings";
    assert_eq!(shown(&part, 9), last);
    press(&mut part, &home, &pane(9), &[Code::Enter]);
    assert!(part.open());
}

#[test]
fn an_open_login_lists_its_sessions_only_where_no_other_part_does() {
    let (mut part, home) = (Usage::default(), crate::sample::nine());
    let opens = |line: &&Line| line.tap.as_ref().is_some_and(|t| t.0.starts_with("open "));
    let count = |part: &Usage, pane: &Cx| part.lines(&home, pane).iter().filter(opens).count();
    let (beside, low) = (None, cx(48));
    let high = Cx {
        beside,
        ..tall(48, 60)
    };
    // A low pane may have to give it the whole column, and the screen finds out if it fits.
    for (pane, takes) in [(high, false), (low, true)] {
        part.leave();
        part.enter(From::Above, &home, &pane);
        press(&mut part, &home, &pane, &[Code::Enter]);
        assert_eq!((part.open(), count(&part, &pane)), (takes, 0));
    }
    let alone = Cx { room: None, ..low };
    assert!(count(&part, &alone) > 0);
}

// [usage.line] [usage.forecast] One five-hour window opens on Wednesday.
// The combined balance doesn't rise until the following Monday.
#[test]
fn a_login_can_return_days_before_the_chart_rises() {
    use vapor_core::usage_outlook::{Meter, forecast};
    use vapor_proto::{QuotaWindow, UsageReading};

    let now = NOW - 2 * DAY - 5 * HOUR - 20 * 60; // Tuesday at 10am.
    let window = |used, at, span| QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: Some(at),
        window_secs: span,
    };
    let login = |id: &str, client, size, (before, used), reset, five: bool| {
        let reading = |at, used| UsageReading {
            from_secs: at,
            to_secs: at,
            weekly: window(used, reset, WEEK),
            five_hour: five.then(|| window(0, now + HOUR, 5 * HOUR)),
        };
        Meter {
            id: id.into(),
            client,
            agents: None,
            size,
            usable: true,
            readings: vec![reading(now - 3 * HOUR, before), reading(now, used)],
            slides: false,
            parked: false,
            stays: false,
            limited_until: 0,
            claim_after: 0,
            claim_cooldown: 0,
            credits: Vec::new(),
            to_claim: 0,
        }
    };
    let first = login(
        "a",
        Client::Claude,
        32.0,
        (900, 1950),
        now + 146 * HOUR,
        false,
    );
    let last = login("b", Client::Codex, 1.0, (7430, 7430), now + WEEK, true);
    let result = forecast(&[first, last], now, false, true);
    let mut home = metered();
    home.usage.outlook = result.all;
    home.usage.curve = result.curve;
    let mut part = Usage::default();
    let mut check = |home: &Home, width| {
        let cx = Cx {
            now,
            ..tall(width, 22)
        };
        part.changed(home, &cx);
        let heading = part.head(home, &cx).unwrap().rows(width, false, false)[0].text();
        let lines = part.lines(home, &cx);
        let shown = format!("{heading}\n{}", text(&lines));
        let labels = lines
            .iter()
            .map(Line::text)
            .find(|s| s.contains("now "))
            .unwrap();
        assert!(labels.contains("Mon"), "{width}: {labels}");
        for words in ["Sessions may pause", "Wed 9am–2pm"] {
            assert_eq!(
                shown.matches(words).count(),
                1,
                "{width}: {words} in {shown}"
            );
        }
    };
    for width in [27, 30, 35, 36, 40, 48, 60, 76, 80, 92] {
        check(&home, width);
    }
    // Keep the whole interval or leave it out. Don't push out a login
    // or the two rows of the curve and their day labels.
    let narrow = Cx { now, ..cx(27) };
    for high in CURVE.0..=CURVE.1 {
        let rows = above(high, &home, &narrow);
        assert_eq!(rows.len(), high + 1);
        assert!(curves(&rows) >= CURVE.0);
        for event in ["Sessions may pause", "Wed 9am–2pm"] {
            assert_eq!(text(&rows).contains(event), high >= CURVE.0 + 2);
        }
    }
    home.usage.rates = None;
    check(&home, 27);
    check(&home, 40);
    home.usage.clients.truncate(1);
    check(&home, 27);
    check(&home, 40);
}

// [usage.forecast]
#[test]
fn rows_to_spare_go_to_the_curve_of_all_logins() {
    let (part, mut home) = (Usage::default(), busy());
    let short = text(&part.lines(&home, &cx(48)));
    let high = |home: &Home, room| {
        let lines = part.lines(home, &tall(48, room));
        assert!(lines.len() <= room.into(), "{} in {room}", lines.len());
        curves(&lines)
    };
    let wanted = [
        (7, 0),
        (8, 2),
        (12, 2),
        (13, 2),
        (14, 2),
        (15, 2),
        (16, 2),
        (17, 3),
        (19, 5),
        (20, 6),
        (60, 6),
    ];
    for (room, rows) in wanted {
        assert_eq!(high(&home, room), rows, "{room}");
    }
    assert_eq!(text(&part.lines(&home, &tall(48, 12))), short);
    let shown = text(&part.lines(&home, &tall(48, 16)));
    let rows: Vec<_> = shown.lines().collect();
    assert!(rows[0].ends_with("  Sessions may pause"), "{shown}");
    assert!(rows[1].ends_with("  Sat 10pm–Sun 5am"), "{shown}");
    assert!(
        rows[2].starts_with(" now ") && rows[3].is_empty(),
        "{shown}"
    );
    // Its height says nothing about how the logins are doing, so nothing moves.
    for login in &mut home.usage.logins {
        (login.state, login.windows[0].left) = (LoginState::Empty, 0);
    }
    for (room, rows) in wanted {
        assert_eq!(high(&home, room), rows, "{room}");
    }
}

// [usage.line] [usage.login]
#[test]
fn a_low_pane_keeps_the_curve_and_folds_the_logins_that_matter_least() {
    let home = crate::sample::nine();
    let pane = |room| Cx {
        room: Some(room),
        ..cx(48)
    };
    for (room, high, logins) in [
        // Three clients, the highlight, and the row that opens the rest need five.
        (7, 0, "alex, kim, ana, 5h, ben, mia, ↓ 4 more"),
        (8, 2, "alex, ana, 5h, mia, ↓ 6 more"),
        (9, 2, "alex, ana, 5h, ben, mia, ↓ 5 more"),
        (10, 2, "alex, kim, ana, 5h, ben, mia, ↓ 4 more"),
        (11, 2, "alex, kim, ana, 5h, ben, joe, mia, ↓ 3 more"),
    ] {
        let lines = idle().lines(&home, &pane(room));
        assert!(lines.len() <= room.into(), "{} in {room}", lines.len());
        assert_eq!(curves(&lines), high, "{room}");
        // The days stand right above the logins.
        let list = if high > 0 { high + 1 } else { 0 };
        assert_eq!(names(&lines[list..]), logins, "{room}");
    }
    // The row that opens the rest leaves the curve where it is.
    let (mut part, low) = (Usage::default(), pane(8));
    part.enter(From::Above, &home, &low);
    press(&mut part, &home, &low, &[Code::Down; 3]);
    assert!(names(&part.lines(&home, &low)).ends_with(">↓ 6 more"));
    press(&mut part, &home, &low, &[Code::Enter]);
    let lines = part.lines(&home, &low);
    assert_eq!((part.open(), curves(&lines)), (true, 2));
    // Every login has a row then, and the first one that had none has the highlight.
    let rows = lines
        .iter()
        .filter(|line| line.key.contains('-') && !is_blank(line));
    let rows: Vec<_> = rows.cloned().collect();
    assert_eq!(names(&rows), "alex, >kim, sam, ana, 5h, ben, joe, mia, noa");
}

// [usage.line] [usage.login]
#[test]
fn an_opened_list_has_a_row_for_every_login_before_the_curve() {
    let home = crate::sample::nine();
    let mut without = home.clone();
    without.usage.curve = None;
    let part = Usage {
        whole: true,
        ..idle()
    };
    let pane = |width, rows| Cx {
        rows,
        room: Some(rows),
        ..cx(width)
    };
    let gaps = |lines: &[Line]| lines.iter().filter(|line| is_blank(line)).count();
    for width in [22, 30, 36, 47, 48, 60, 69] {
        // The names of the columns, eight rows of logins, a tight five hours, and the last row
        // after an empty one. The narrowest pane has no names, and two last rows.
        let most = part.lines(&without, &pane(width, 40));
        let all = most.len() - gaps(&most) + 1;
        assert_eq!(all, 12, "{width}");
        let (mut highest, mut apart) = (0, false);
        for rows in 3..40 {
            let lines = part.lines(&home, &pane(width, rows));
            let (high, rows) = (curves(&lines), usize::from(rows));
            let shown = format!("{width}x{rows}\n{}", text(&lines));
            assert_eq!(lines.len() > rows, all > rows, "{shown}");
            let plain = part.lines(&without, &pane(width, rows as u16));
            assert_eq!(plain.len() > rows, all > rows, "{}", text(&plain));
            let twice = lines.windows(2).any(|pair| pair.iter().all(is_blank));
            assert!(!twice && !lines.last().is_some_and(is_blank), "{shown}");
            // The list is open, so a tap on the curve has nothing to open.
            let opens = |line: &Line| line.tap == Some(Tap(COMPACT.into()));
            assert!(!lines.iter().any(opens), "{shown}");
            // It takes at most a third of a list that scrolls, and with a row to spare it's
            // there. In a higher pane it gets lower only once: where each login has a second
            // row for a thumb.
            match rows {
                0..11 => assert!((1..=rows / 3).contains(&high), "{shown}"),
                11..=12 => assert_eq!(high, 0, "{shown}"),
                _ => {
                    let thumbs = gaps(&lines) > 2;
                    if thumbs && !apart {
                        assert!(highest > CURVE.0, "{shown}");
                        highest = CURVE.0;
                    }
                    assert!(thumbs || !apart, "{shown}");
                    assert!((1..=6).contains(&high) && high >= highest, "{shown}");
                    (highest, apart) = (high, thumbs);
                }
            }
        }
        assert_eq!((highest, apart), (6, width < 48), "{width}");
    }
    // Two rows stay free for a tight five hours, unless the curve is a low one.
    let high = |home: &Home, rows| curves(&part.lines(home, &pane(48, rows)));
    let heights: Vec<_> = (13..24).map(|rows| high(&home, rows)).collect();
    assert_eq!(heights, [1, 1, 2, 2, 2, 2, 3, 4, 5, 6, 6]);
    let mut tight = home.clone();
    let windows = tight.usage.logins[0].windows.iter_mut();
    windows
        .filter(|window| window.name == FIVE_HOURS)
        .for_each(|window| window.left = 9);
    for rows in 18..24 {
        assert_eq!(high(&tight, rows), high(&home, rows), "{rows}");
        let count = |home| part.lines(home, &pane(48, rows)).len();
        assert_eq!(count(&tight), count(&home) + 1, "{rows}");
    }
    // In a narrow pane the line that separated the chart from the logins
    // names the chart instead. One gap remains before the controls.
    let apart = |home, width, rows| gaps(&part.lines(home, &pane(width, rows)));
    assert_eq!([20, 40].map(|rows| apart(&home, 40, rows)), [1, 8]);
    assert!(
        part.lines(&home, &pane(40, 20))[0]
            .text()
            .contains("Combined weekly quota left")
    );
    assert_eq!([20, 40].map(|rows| apart(&without, 40, rows)), [1, 8]);
    // In the narrowest pane, the last buttons have a row each, with an empty one between them.
    assert_eq!([20, 40].map(|rows| apart(&home, 22, rows)), [1, 9]);
    // A list with one group spread out begins with the curve, too, if it scrolls anyway.
    let part = Usage {
        spread: Some(Client::Claude),
        ..Usage::default()
    };
    let lines = part.lines(&home, &pane(48, 10));
    assert!(lines.len() > 10 && curves(&lines) > 0, "{}", text(&lines));
}

// [usage.line] [usage.login]
#[test]
fn nothing_that_a_login_says_gives_way_to_the_curve() {
    let offers = |home: &mut Home| home.usage.logins[0].to_claim = 1;
    let shares = |home: &mut Home| {
        let login = &mut home.usage.logins[0];
        login.uses = Some(Uses {
            files: Files::Shared,
            first: Some("claude-a".into()),
            waits: false,
        });
        login.changed = Some(Change {
            what: Changed::Added,
            by: None,
            at: NOW - HOUR,
        });
    };
    type Case = (fn(&mut Home), &'static str, bool);
    let cases: [Case; 3] = [
        (offers, "Free reset", false),
        (shares, "Uses your instructions", false),
        (|_| {}, "details", true),
    ];
    for (change, says, open) in cases {
        let mut home = crate::sample::nine();
        change(&mut home);
        let mut without = home.clone();
        without.usage.curve = None;
        for width in [30, 40, 48, 60] {
            let mut has_both = false;
            for rows in 8..60 {
                let pane = Cx {
                    rows,
                    room: Some(rows),
                    ..cx(width)
                };
                let mut part = Usage {
                    whole: true,
                    ..Usage::default()
                };
                if open {
                    let id = home.usage.logins[0].id.clone();
                    part.tap(&Tap(format!("login {id}")), &home, &pane);
                    assert_eq!(part.step, Some(Step::Menu));
                }
                let lines = part.lines(&home, &pane);
                let shown = format!("{width}x{rows}\n{}", text(&lines));
                assert!(open || shown.contains(says), "{shown}");
                let rows = usize::from(rows);
                if part.lines(&without, &pane).len() <= rows {
                    assert!(lines.len() <= rows, "{shown}");
                    has_both |= curves(&lines) > 0;
                }
            }
            assert!(has_both, "{says} {width}");
        }
    }
}

// [usage.line]
#[test]
fn the_curve_above_an_open_login_takes_every_row_that_is_free() {
    let mut lower = 0;
    for home in [busy(), crate::sample::nine()] {
        let mut without = home.clone();
        without.usage.curve = None;
        for width in [22, 30, 36, 47, 48, 60, 69] {
            for rows in 8..60 {
                let pane = Cx {
                    rows,
                    room: Some(rows),
                    ..cx(width)
                };
                let mut part = Usage {
                    whole: true,
                    ..Usage::default()
                };
                let high = |part: &Usage| {
                    let count = |home| curves(&part.lines(home, &pane));
                    count(&home) - count(&without)
                };
                let most = high(&part);
                let id = home.usage.logins[0].id.clone();
                part.tap(&Tap(format!("login {id}")), &home, &pane);
                let (high, used) = (high(&part), part.lines(&home, &pane).len());
                // The least curve has its days in the same row, so the next one needs two more.
                if (1..most).contains(&high) {
                    let next = if high == 1 { 2 } else { 1 };
                    assert!(used + next > rows.into(), "{width}x{rows} {high} {used}");
                    lower += 1;
                }
            }
        }
    }
    assert!(lower > 50, "{lower}");
}

// [usage.line] Nobody can tell a missing chart from a broken one, so the panel says when it
// comes.
#[test]
fn a_new_setup_says_when_the_chart_and_the_rates_start() {
    let part = Usage::default();
    let mut home = crate::sample::too_soon();
    for rates in [metered().usage.rates, None] {
        home.usage.rates = rates;
        for width in [30, 36, 44, 48, 60, 69, 70, 78, 92] {
            let lines = part.lines(&home, &tall(width, 24));
            let shown = text(&lines);
            let says = lines
                .iter()
                .flat_map(|line| line.left.iter().chain(&line.right));
            let says = says.filter_map(|piece| match piece {
                Piece::Text { tone, text, .. } if *tone == Tone::Dim => Some(text.trim()),
                _ => None,
            });
            let says: Vec<_> = says.flat_map(str::split_whitespace).collect();
            let says = says.join(" ");
            for word in ["Chart", "and", "rates", "need", "3h", "of", "readings"] {
                assert!(says.contains(word), "{width}: {word} missing in {shown}");
            }
            let has_rates = home.usage.rates.is_some() && width >= 36;
            assert_eq!(shown.contains("tok/day"), has_rates, "{width}: {shown}");
            assert!(!shown.contains("Rate") && !shown.contains("%/h"), "{shown}");
            assert_eq!(curves(&lines), 0);
            // One empty row at most, wherever the words stand.
            let twice = lines.windows(2).any(|pair| pair.iter().all(is_blank));
            assert!(!twice, "{width}: {shown}");
        }
    }
    // The logins come before a sentence, and so does the empty row under them. It is there as
    // soon as the panel has a row for everything.
    let all = part.lines(&home, &tall(48, 30)).len();
    for room in 10..30 {
        let lines = part.lines(&home, &tall(48, room));
        let shown = text(&lines);
        let says = shown.contains("readings");
        assert_eq!(says, usize::from(room) >= all, "{room} {all}\n{shown}");
        if says {
            assert!(is_blank(&lines[lines.len() - 2]), "{room}\n{shown}");
        }
    }
    let low = part.lines(&home, &tall(48, 12));
    let shown = text(&low);
    assert!(
        !shown.contains("readings") && !shown.contains("more"),
        "{shown}"
    );
    // Where the chart waits for something else, a few hours of readings don't bring it.
    let empty = Outlook::Empty {
        resets: Some(NOW + DAY),
        to_claim: 0,
    };
    let old = Outlook::Stale { read: NOW - DAY };
    for outlook in [Outlook::NotRead, Outlook::NoneUsable, old, empty] {
        home.usage.outlook = outlook;
        for width in [48, 92] {
            let shown = text(&part.lines(&home, &tall(width, 24)));
            assert!(!shown.contains("readings"), "{shown}");
        }
    }
}

// [usage.line] [usage.forecast]
#[test]
fn a_missing_pace_leaves_the_combined_balance_visible() {
    let mut home = metered();
    home.usage.curve = None;
    home.usage.outlook = Outlook::TooSoon { left: 43 };
    let missing = &mut home.usage.clients[0];
    missing.outlook = Outlook::TooSoon {
        left: missing.left.unwrap(),
    };
    assert_eq!(missing.client, Client::Codex);
    for login in &mut home.usage.logins {
        if login.client == Client::Codex {
            login.speed = None;
        }
    }
    for width in [40, 60, 80, 104] {
        let shown = text(&Usage::default().lines(&home, &tall(width, 24)));
        for label in [
            "43% left overall",
            "Codex needs",
            "3h",
            "readings",
            "tok/day",
        ] {
            assert!(
                shown.contains(label),
                "{width} cells, missing {label} in {shown}"
            );
        }
    }
    home.usage.clients[1].outlook = Outlook::TooSoon { left: 38 };
    let shown = text(&Usage::default().lines(&home, &tall(104, 24)));
    assert!(shown.contains("Chart needs 3h of readings"), "{shown}");

    // An idle week with no scheduled reset can have a measured speed of zero.
    // A different client may have been empty for its whole history.
    home.usage.clients[0].left = Some(100);
    home.usage.clients[0].outlook = Outlook::TooSoon { left: 100 };
    home.usage.logins[0].speed = Some(0);
    home.usage.clients[1].left = Some(0);
    home.usage.clients[1].outlook = Outlook::Empty {
        resets: None,
        to_claim: 0,
    };
    let shown = text(&Usage::default().lines(&home, &tall(104, 24)));
    assert!(shown.contains("Chart needs 3h of readings"), "{shown}");
    assert!(!shown.contains("Codex needs"), "{shown}");
}

// [usage.line]
#[test]
fn home_footer_chart_names_the_combined_quota_above_the_login_rows() {
    let home = metered();
    let part = Usage::default();
    assert_eq!(caption(&home, WORDS), "Combined quota left");
    assert_eq!(caption(&home, 22), "Combined quota left");
    assert_eq!(caption(&home, 14), "Total left");
    assert_eq!(caption(&home, 6), "Left");
    for width in [40, 52, 60] {
        let shown = text(&part.lines(&home, &tall(width, 22)));
        for label in ["Combined quota left", "tok/hr", "tok/day", "tok/wk"] {
            assert!(shown.contains(label), "missing {label} at {width}\n{shown}");
        }
    }
}

// [usage.line] [usage.login]
#[test]
fn the_chart_names_the_combined_balance_and_shows_limits_on_switching() {
    let mut home = metered();
    let mut part = Usage::default();
    let pane = tall(100, 16);
    let set = |home: &mut Home, setting, on| {
        home.settings
            .rows
            .iter_mut()
            .find(|r| r.setting == setting)
            .unwrap()
            .on = on;
    };
    let shown = |home: &Home| text(&part.lines(home, &pane));
    let before = shown(&home);
    for label in [
        "Rate Agents",
        "Combined weekly quota left",
        "resets Mon",
        "Sessions may pause Sat 10pm–Sun 5am",
        "tok/hr",
        "tok/day",
        "tok/wk",
    ] {
        assert!(before.contains(label), "missing {label} in {before}");
    }
    let codex = &home.usage.clients[0];
    let own = format!("Codex {}% left, limit ~Sat 11am", codex.left.unwrap());
    assert!(heading(&part, &home, 130).contains(&own));
    let mut single = home.clone();
    single.usage.clients.drain(..2);
    assert_eq!(caption(&single, WORDS), "Weekly quota left");
    for switch in [Setting::SwitchLogins, Setting::OtherClients] {
        set(&mut home, switch, false);
        part.changed(&home, &pane);
        let off = text(&part.lines(&home, &pane));
        assert!(
            off.contains("Combined weekly quota left · No client switches"),
            "{off}"
        );
        let compact = text(&part.compact(&home, &Cx { rows: 3, ..cx(80) }));
        assert!(compact.contains("No client switches"), "{compact}");
        set(&mut home, switch, true);
    }
    for rows in 1..=3 {
        let compact = text(&part.compact(&home, &Cx { rows, ..cx(80) }));
        assert!(compact.contains("Combined weekly quota left"), "{compact}");
    }
    home.settings.rows.clear();
    home.usage.clients[2].left = None;
    home.usage.clients[2].outlook = Outlook::NoneUsable;
    part.changed(&home, &pane);
    let fewer = text(&part.lines(&home, &pane));
    assert!(fewer.contains("Combined weekly quota left"), "{fewer}");
    assert!(!fewer.contains("switching"));
    let mut mixed = home.clone();
    mixed.usage.logins[0].windows[0].name = "Month".into();
    let panel = text(&part.lines(&mixed, &pane));
    assert!(panel.contains("Combined quota left"), "{panel}");
    assert!(!panel.contains("weekly"));
    for width in [40, 60, 80] {
        let narrow = text(&part.lines(&home, &tall(width, 22)));
        for label in ["Combined", "quota left", "tok/day"] {
            assert!(narrow.contains(label), "{width} cells\n{narrow}");
        }
    }
}

// [usage.line]
#[test]
fn switching_in_the_chart_respects_clients_kept_separate() {
    let mut home = metered();
    let split = |home: &mut Home, client| {
        for login in home.usage.logins.iter_mut().filter(|l| l.client == client) {
            login.uses = Some(Uses {
                files: Files::Separate,
                first: None,
                waits: false,
            });
        }
    };
    split(&mut home, Client::Codex);
    assert_eq!(
        caption(&home, 56),
        "Combined weekly quota left · Codex separate"
    );
    home.usage.clients[2].left = None;
    assert_eq!(
        caption(&home, 56),
        "Combined weekly quota left · Clients separate"
    );
    the(&mut home, "codex-a").uses = None;
    assert_eq!(caption(&home, 56), "Combined weekly quota left");
}

#[test]
fn a_wide_column_has_the_curve_beside_the_logins() {
    let (mut part, mut home) = (Usage::default(), busy());
    let lines = part.lines(&home, &cx(92));
    // The words have two rows, so the curve stays where it is when they need the second one.
    assert_eq!(curves(&lines), 5, "between the forecast and the days");
    assert_eq!(
        lines.len(),
        9,
        "it adds no row to eight logins and the last one"
    );
    let rows: Vec<_> = lines.iter().map(Line::text).collect();
    let row = |n: usize| rows[n].trim_end();
    assert!(row(0).ends_with("  Sessions may pause Sat 10pm–Sun 5am"));
    assert!(row(7).contains("0 agents  now ") && row(7).ends_with("Mon"));
    for line in &lines[..8] {
        let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
        let both = (cells(&line.left), cells(&line.right));
        assert_eq!(both, (TABLE.into(), usize::from(92 - TABLE - GAP)));
    }
    // Opening a login frees the curve area for details and keeps that login selected.
    part.tap(&Tap("login codex-a".into()), &home, &cx(92));
    let open = part.lines(&home, &cx(92));
    assert_eq!(curves(&open), 0);
    let first = open.iter().find(|line| line.key == "codex-a").unwrap();
    assert!(first.marked && first.text().contains("[59%]") && first.text().ends_with(" 4"));
    assert!(text(&open).contains("59% left, resets Sun 5am"));
    // It stands there from the first column on that has room for the words, too.
    let beside = |width| {
        let lines = Usage::default().lines(&home, &cx(width));
        let rows = lines.iter().filter(|line| line.key.contains('-'));
        let mut pieces = rows.flat_map(|line| line.left.iter().chain(&line.right));
        pieces.any(|piece| matches!(piece, Piece::Curve(_)))
    };
    assert_eq!([WIDE - 1, WIDE].map(beside), [false, true]);
    assert_eq!(WIDE, 70);
    // Two logins have room for a curve only where the pane has rows to spare.
    home.usage.logins.truncate(2);
    let high = |pane| curves(&Usage::default().lines(&home, &pane));
    assert_eq!(
        [3, 4, 8, 9, 11, 60].map(|room| high(tall(92, room))),
        [0, 2, 3, 4, 6, 6]
    );
    // The token rates come only after a good curve.
    let mut home = metered();
    let mut has_rates = 0;
    for logins in (1..=8).rev() {
        home.usage.logins.truncate(logins);
        for room in 3..=20 {
            let lines = Usage::default().lines(&home, &tall(92, room));
            let shown = text(&lines);
            if shown.contains("tok/") {
                assert!(curves(&lines) >= BESIDE.0, "{logins} in {room}\n{shown}");
                has_rates += 1;
            }
        }
    }
    assert!(has_rates > 40, "{has_rates}");
}

// [usage.line]
#[test]
fn the_words_beside_the_curve_never_end_in_the_middle() {
    let shown = |home: &Home, cx: Cx| {
        let lines = Usage::default().lines(home, &cx);
        let high = curves(&lines);
        let right = lines.into_iter().map(|line| line.right);
        let words = right.take_while(|row| !matches!(row[..], [] | [Piece::Curve(_), ..]));
        let words = words.map(|row| Line::new("", row).text().trim().to_owned());
        let words = words.filter(|row| !row.is_empty());
        (words.collect::<Vec<_>>().join(" / "), high)
    };
    let (mut home, saturday, read) = (all_ready(), NOW + 55 * HOUR, NOW - 42 * 60);
    // All of them can take work, so the words are as long as they get.
    let mut few = home.clone();
    few.usage.logins.truncate(4);
    let depleted = |at, resets| Outlook::Depleted {
        at,
        resets: Some(resets),
        to_claim: 0,
    };
    for (outlook, wide, narrow, low) in [
        (
            depleted(saturday, saturday + 7 * HOUR),
            "Sessions may pause Sat 10pm–Sun 5am",
            "Sessions may pause / Sat 10pm–Sun 5am",
            ("", 3),
        ),
        (
            depleted(NOW, saturday),
            "Sessions paused until Sat 10pm",
            "Sessions paused / until Sat 10pm",
            ("", 3),
        ),
        (
            Outlook::Stale { read },
            "A login was last read 42m ago",
            "A login was last / read 42m ago",
            ("", 3),
        ),
    ] {
        (home.usage.outlook, few.usage.outlook) = (outlook, outlook);
        assert_eq!(
            shown(&home, cx(92)),
            (format!("{wide} / Combined weekly quota left"), 5)
        );
        assert_eq!(
            shown(&home, cx(78)),
            (format!("{narrow} / Combined weekly quota left"), 4)
        );
        // With four rows in all, the curve keeps its own, and only a whole part stands above it.
        let four = Cx {
            room: Some(5),
            ..cx(78)
        };
        assert_eq!(shown(&few, four), (low.0.into(), low.1));
    }
}

/// Every login can take work, and no mission is active.
fn all_ready() -> Home {
    let mut home = busy();
    home.missions.clear();
    for login in &mut home.usage.logins {
        login.state = LoginState::Ready;
    }
    home
}

/// The row of the heading in a column of this width.
fn heading(part: &Usage, home: &Home, width: u16) -> String {
    let head = part.head(home, &cx(width)).unwrap();
    head.rows(width, false, false)[0].text()
}

// [usage.line] One login can take work again before the weekly balance rises.
// Keep every balance in the heading even when the time would fit by itself.
#[test]
fn the_heading_keeps_balances_when_a_limit_is_due_and_the_chart_names_the_wait() {
    use vapor_proto::home::Refill;
    let mut home = evening();
    home.usage.outlook = Outlook::Depleted {
        at: NOW + 2 * DAY + 8 * HOUR + 40 * 60,
        resets: Some(NOW + 2 * DAY + 9 * HOUR + 40 * 60),
        to_claim: 0,
    };
    home.usage.curve.as_mut().unwrap().refills = vec![Refill {
        at: NOW + 4 * DAY,
        before: 0,
        after: 700,
    }];
    let part = Usage::default();
    for pictures in [false, true] {
        for width in [40, 52, 60, 80, 112] {
            let pane = Cx {
                pictures,
                ..tall(width, 22)
            };
            let header = part.head(&home, &pane).unwrap().rows(width, false, false)[0].text();
            for client in &home.usage.clients {
                assert!(
                    header.contains(&format!("{}%", client.left.unwrap())),
                    "{width}: {header}"
                );
            }
            assert!(header.to_lowercase().contains("left"), "{width}: {header}");
            if header.contains('~') {
                assert!(header.contains("limit ~"), "{width}: {header}");
            }
            let panel = text(&part.lines(&home, &pane));
            for word in ["Sessions may pause", "Sun 12am–1am", "Combined"] {
                assert!(panel.contains(word), "{width}: {word} in {panel}");
            }
            for word in ["login back", "refill", "3 clients", "own pace"] {
                assert!(!panel.contains(word), "{width}: {word} in {panel}");
            }
        }
    }
}

// [usage.line] [usage.login] The heading and the login's row can each show another form of it.
#[test]
fn every_form_of_a_return_names_the_same_day() {
    let name = |says: &str| {
        let is_name = |word: &&str| {
            matches!(word.len(), 2 | 3)
                && word.starts_with(char::is_uppercase)
                && word.chars().all(char::is_alphabetic)
        };
        says.split(' ').find(is_name).map(|s| s[..2].to_owned())
    };
    let mut named = 0;
    for quarter in 1..8 * 24 * 4 {
        let [long, short] = rows::returns(NOW + quarter * HOUR / 4, &cx(80));
        assert!(long.len() <= 15 && short.len() <= 9, "{long}, {short}");
        assert_eq!(name(&long), name(&short), "{long}, {short}");
        let when = forecast::when(NOW + quarter * HOUR / 4, NOW, 0);
        assert_eq!(name(&long), name(&when), "{when}, {long}");
        named += usize::from(name(&long).is_some());
    }
    assert!(named > 7 * 24 * 4, "{named}");
}

// [usage.line]
#[test]
fn the_wait_applies_to_sessions_even_when_a_login_can_still_take_work() {
    fn separate(login: &mut Login) {
        login.uses = Some(Uses {
            files: Files::Separate,
            first: None,
            waits: false,
        });
    }
    let mut home = all_ready();
    let says = |home: &Home| text(&Usage::default().lines(home, &cx(92))[..1]);
    let wait = "  Sessions may pause Sat 10pm–Sun 5am";
    assert!(says(&home).contains(wait));
    let Outlook::Depleted {
        at,
        resets: Some(first),
        ..
    } = home.usage.outlook
    else {
        panic!("the logins last");
    };
    // One login keeps some for the manager of an active mission, until nothing is left at all.
    let mut managed = home.clone();
    managed.missions = busy().missions;
    managed.missions.truncate(1);
    assert!(says(&managed).contains(wait));
    managed.usage.outlook = Outlook::Empty {
        resets: Some(first),
        to_claim: 0,
    };
    assert!(says(&managed).contains("  Sessions paused until Sun 5am"));
    managed.usage.outlook = home.usage.outlook;
    managed.missions[0].state = MissionState::Paused;
    assert!(says(&managed).contains(wait));
    let held = LoginState::OnHold {
        until: None,
        reason: String::new(),
    };
    for state in [held, LoginState::SignedOut, LoginState::Parked] {
        let login = &mut home.usage.logins[0];
        (login.state, login.windows[0].left) = (state, 62);
        assert!(says(&home).contains(wait));
        home.usage.logins[0].windows[0].left = 0;
        assert!(says(&home).contains(wait));
    }
    // The forecast doesn't count these either.
    let others: [fn(&mut Login); 4] = [
        separate,
        |login| login.by_name = true,
        |login| login.windows.clear(),
        // Codex can report its five hours alone.
        |login| login.windows.retain(Window::is_five_hours),
    ];
    for change in others {
        let mut home = all_ready();
        let login = &mut home.usage.logins[0];
        change(login);
        assert!(login.windows.iter().all(|window| window.left > 0));
        assert!(says(&home).contains(wait), "{}", says(&home));
    }
    // One of their limits is full now. The login has room again before that time, or before the
    // return that the words name, or later.
    let limits: [fn(&mut Login); 4] = [
        |login| {
            login.windows.retain(Window::is_five_hours);
            login.state = LoginState::Empty;
        },
        |login| {
            separate(login);
            login.windows.reverse();
            login.state = LoginState::Empty;
        },
        |login| login.state = LoginState::SignedOut,
        |login| {
            login.state = LoginState::OnHold {
                until: None,
                reason: String::new(),
            };
        },
    ];
    for change in limits {
        let mut home = all_ready();
        change(&mut home.usage.logins[0]);
        for resets in [
            Some(at - 1),
            Some(at + 1),
            Some(first - 1),
            Some(first),
            Some(first + 1),
            None,
        ] {
            let limit = &mut home.usage.logins[0].windows[0];
            (limit.left, limit.resets) = (0, resets);
            assert!(says(&home).contains(wait), "{resets:?}: {}", says(&home));
        }
    }
}

// [usage.line]
#[test]
fn the_heading_keeps_each_clients_balance_before_its_estimate() {
    let mut home = busy();
    let shown = |home: &Home, width| heading(&Usage::default(), home, width);
    for (width, words) in [
        (
            130,
            "Codex 32% left, limit ~Sat 11am · Claude 38% left, limit ~Sat 10pm · Antigravity 87% left",
        ),
        (
            80,
            "Codex 32% left · Claude 38% left · Antigravity 87% left",
        ),
        (50, "Left  Cdx 32% · Cld 38% · Agy 87%"),
        (45, "Left Cdx 32% Cld 38% Agy 87%"),
        (40, "Left Cdx 32% Cld 38% Agy 87%"),
        (37, "Cdx 32% Cld 38% Agy 87%"),
        (33, "Cdx 32% Cld 38%"),
    ] {
        assert_eq!(shown(&home, width), format!("◔ Usage  {words}"));
    }
    let mut says = |outlook, left| {
        (home.usage.clients[0].outlook, home.usage.clients[0].left) = (outlook, left);
        [130, 47].map(|width| {
            let words = shown(&home, width);
            let first = words.split(" · ").next().unwrap();
            first
                .rsplit("Codex ")
                .next()
                .unwrap()
                .rsplit("Cdx ")
                .next()
                .unwrap()
                .to_owned()
        })
    };
    let runs_out = |hours| Outlook::Depleted {
        at: NOW + hours * HOUR / 2,
        resets: None,
        to_claim: 0,
    };
    let empty = |resets| Outlook::Empty {
        resets,
        to_claim: 0,
    };
    assert_eq!(says(runs_out(1), Some(3)), ["3% left, limit in 30m", "3%"]);
    assert_eq!(
        says(runs_out(13), Some(30)),
        ["30% left, limit ~10pm", "30%"]
    );
    assert_eq!(
        says(empty(Some(NOW + 66 * HOUR)), Some(0)),
        ["0% left, ready Sun 9am", "0%"]
    );
    // It gives the time that the login's row does.
    assert_eq!(
        says(empty(Some(NOW + 615 * 60)), Some(0)),
        ["0% left, ready Fri 1:35am", "0%"]
    );
    assert_eq!(says(empty(None), Some(0)), ["0% left", "0%"]);
    // [usage.line] A shorter limit can make a client wait with part of its week left.
    assert_eq!(
        says(empty(Some(NOW + 66 * HOUR)), Some(63)),
        ["63% left, at limit until Sun 9am", "63% wait"],
    );
    assert_eq!(
        says(empty(None), Some(63)),
        ["63% left, at limit", "63% wait"]
    );
    let lasts = Outlook::OnPace { resets: NOW };
    assert_eq!(says(lasts, Some(4)), ["4% left", "4%"]);
    // Only what missions keep is left, and somebody who asks for it can use that, too.
    assert_eq!(says(runs_out(0), Some(8)), ["8% left, at limit", "8% wait"]);
    assert_eq!(says(Outlook::NotRead, None), ["not read", "not read"]);
    assert_eq!(says(Outlook::NoneUsable, None), ["sign in", "sign in"]);
}

// [usage.line] A folded list can hide every row, including the last read time.
#[test]
fn an_old_client_balance_keeps_its_age_in_the_heading() {
    let mut home = one(|login| login.read = Some(NOW - 10 * HOUR));
    home.usage.clients.retain(|c| c.client == Client::Claude);
    let stale = Outlook::Stale {
        read: NOW - 10 * HOUR,
    };
    home.usage.outlook = stale;
    home.usage.clients[0].outlook = stale;
    home.usage.clients[0].left = Some(80);
    for width in [36, 40, 60, 80] {
        let words = heading(&Usage::default(), &home, width);
        assert!(
            words.contains("80%") && words.contains("10h"),
            "{width}: {words}"
        );
    }
}

fn five_hour_reading() -> Home {
    let mut home = one(|login| {
        login.windows.remove(0);
        login.windows[0].left = 35;
        login.windows[0].resets = Some(NOW + HOUR);
        login.read = Some(NOW);
    });
    home.usage.clients.retain(|c| c.client == Client::Claude);
    home.usage.clients[0].outlook = Outlook::NotRead;
    home.usage.clients[0].left = None;
    home
}

// [usage.line] Some clients report only a five-hour allowance. Show which
// window we know, without making it the week's remaining balance.
#[test]
fn a_five_hour_reading_stays_visible_without_a_week() {
    let mut home = five_hour_reading();
    let shown = |home: &Home| heading(&Usage::default(), home, 60);
    let words = shown(&home);
    assert!(
        words.contains("35% left") && words.contains("5h"),
        "{words}"
    );
    let login = &mut home.usage.logins[0];
    login.windows[0].left = 0;
    login.state = LoginState::Empty;
    let words = shown(&home);
    assert!(
        words.contains("0%") && words.contains("5h") && words.contains("reset"),
        "{words}"
    );
}

// [usage.line] A client may stop a turn before the five-hour meter
// catches up. Its ordinary reset says nothing about that interruption.
#[test]
fn a_session_limit_overrides_a_positive_five_hour_reading_without_a_week() {
    let mut home = five_hour_reading();
    home.usage.logins[0].state = LoginState::Empty;
    for width in [40, 60] {
        let words = heading(&Usage::default(), &home, width);
        assert!(
            words.contains("5h 35%") && words.contains("at limit"),
            "{words}"
        );
        assert!(!words.contains("reset"), "{words}");
    }
    home.usage.logins[0].read = Some(NOW - 10 * HOUR);
    let words = heading(&Usage::default(), &home, 60);
    assert!(
        words.contains("at limit") && !words.contains("reset"),
        "{words}"
    );
    assert!(!words.contains("35%") || words.contains("10h"), "{words}");
}

#[test]
fn one_client_keeps_its_name_and_balance_with_the_wait_beside_the_curve() {
    let mut home = busy();
    home.usage.clients.truncate(1);
    let shown = |home: &Home, width| heading(&Usage::default(), home, width);
    let full = "◔ Usage  Codex 32% left, limit ~Sat 11am";
    assert_eq!(shown(&home, 70), full);
    assert_eq!(shown(&home, 45), full);
    assert_eq!(shown(&home, 33), "◔ Usage  Codex 32% left");
    assert_eq!(shown(&home, 25), "◔ Usage  Codex 32%");
    let part = Usage::default();
    for width in [48, 92] {
        let lines = part.lines(&home, &tall(width, 40));
        assert!(text(&lines).contains("Sat 10pm–Sun 5am"), "{width}");
        assert!(text(&lines).contains("Weekly quota left"));
        assert_eq!(curves(&lines), 6, "{width}");
    }
    // An earlier daemon sends only the combined forecast.
    home.usage.clients.clear();
    assert_eq!(
        shown(&home, 50),
        "◔ Usage  Sessions may pause Sat 10pm–Sun 5am"
    );
    assert_eq!(shown(&home, 40), "◔ Usage  Sessions may pause");
}

/// What the last row of the screen says.
fn foot(part: &Usage, home: &Home, width: u16) -> String {
    let foot = part.foot(home, &cx(width));
    let line = crate::fit::line(foot.left, foot.right, width).text();
    line.trim_start().to_owned()
}

// [screen.foot]
#[test]
fn the_last_row_of_the_screen_writes_out_the_highlighted_login() {
    let (mut part, mut home, pane) = (Usage::default(), busy(), cx(76));
    home.usage.logins[0].name = "alex.long-name@example.com".into();
    part.enter(From::Above, &home, &pane);
    let long = "alex.long-name@example.com · Codex Pro · 59% left · 4 agents · 4%/h over 3h";
    let whole = format!("{long}, then 2%/h after 5h · resets Sun 5am  Enter details");
    let without_reset = format!("{long}  ↵ details");
    for (width, words) in [
        (137, whole.as_str()),
        (101, without_reset.as_str()),
        (
            62,
            "alex.long-name@example.com · 59% left · 4 agents  ↵ details",
        ),
        (50, "alex.long-name@example.com · 59% left  ↵ details"),
        (40, "alex.long-name@example.com  ↵ details"),
        (30, "alex.long-name  ↵ details"),
        (20, "coa  ↵ details"),
    ] {
        assert_eq!(foot(&part, &home, width), words, "{width}");
    }
    // Give the measured rate its window even when the forecast keeps the same rate.
    for (speed, usual) in [(Some(40), Some(42)), (None, Some(20)), (Some(0), Some(20))] {
        let login = &mut home.usage.logins[0];
        (login.speed, login.usual_speed) = (speed, usual);
        let same = foot(&part, &home, 131);
        assert!(
            same.contains(" · Codex Pro · 59% left · 4 agents · ")
                && same.contains("resets")
                && !same.contains("then"),
            "{same}"
        );
        assert_eq!(same.contains("4%/h over 3h"), speed == Some(40));
    }
    // An empty one says when it is back, and no percentage.
    let mut empty = home.clone();
    let login = &mut empty.usage.logins[0];
    (login.state, login.windows[0].left) = (LoginState::Empty, 0);
    let says = foot(&part, &empty, 131);
    assert!(
        says.contains("resets Sun 5am") && !says.contains("left"),
        "{says}"
    );
    home.usage.logins[0].state = LoginState::OnHold {
        until: Some(NOW + 18 * HOUR),
        reason: String::new(),
    };
    let held = foot(&part, &home, 90);
    assert!(held.contains(" · paused until Fri 9:20am · "), "{held}");
    press(&mut part, &home, &pane, &[Code::Enter]);
    assert!(foot(&part, &home, 90).ends_with("  Esc close"));
    press(&mut part, &home, &pane, &[Code::Right, Code::Enter]);
    part.close();
    press(&mut part, &home, &pane, &[Code::Home, Code::Up]);
    part.enter(From::Below, &home, &pane);
    assert_eq!(foot(&part, &home, 76), "Enter add a login");
    press(&mut part, &home, &pane, &[Code::Right]);
    assert_eq!(foot(&part, &home, 76), "Enter open");
}

/// Three logins of Claude. The last two are empty.
fn drained() -> Home {
    let mut home = busy();
    let logins = &mut home.usage.logins;
    logins.retain(|login| login.client == Client::Claude);
    (logins[1].state, logins[1].windows[0].left) = (LoginState::Empty, 0);
    for client in &mut home.usage.clients {
        client.next = None;
    }
    home
}

#[test]
fn empty_logins_beside_each_other_share_a_row_until_enter_shows_each() {
    let (mut part, mut home, pane) = (Usage::default(), drained(), cx(48));
    part.enter(From::Above, &home, &pane);
    let keys = |part: &Usage, home: &Home| {
        let lines = part.lines(home, &pane).into_iter();
        let rows = lines
            .filter(|line| !is_blank(line) && !line.key.is_empty())
            .map(|line| {
                let mark = if line.marked { ">" } else { "" };
                format!("{mark}{}", line.key)
            });
        rows.collect::<Vec<_>>().join(" ")
    };
    let shown = text(&part.lines(&home, &pane));
    let row = shown.lines().find(|line| line.contains("2×0")).unwrap();
    assert!(
        row.contains("[0%] ready Mon 7pm ") && row.ends_with(" 1"),
        "{shown}"
    );
    press(&mut part, &home, &pane, &[Code::Down]);
    assert_eq!(keys(&part, &home), "claude-b >claude-a last");
    let both = "Claude A Mon 7pm · Claude C Tue 11pm  Enter show each";
    assert_eq!(foot(&part, &home, 76), both);
    let preview = text(&part.preview("claude-a", &home, &pane));
    assert!(preview.contains("Claude A") && preview.contains("Claude C"));
    assert_eq!(
        preview_head(&part, "claude-a", &home),
        "◔ 2 empty logins  Claude"
    );

    // Each has a row, and a login that is open goes back to them first.
    press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(keys(&part, &home), "claude-b >claude-a claude-c last");
    press(&mut part, &home, &pane, &[Code::Down, Code::Enter]);
    assert_eq!(part.step, Some(Step::Menu));
    press(&mut part, &home, &pane, &[Code::Esc]);
    assert_eq!(keys(&part, &home), "claude-b claude-a >claude-c last");
    press(&mut part, &home, &pane, &[Code::Esc]);
    assert_eq!(keys(&part, &home), "claude-b >claude-a last");
    assert!(!part.open());
    assert_eq!(press(&mut part, &home, &pane, &[Code::Esc]), Did::Pass);
    part.tap(&Tap("login claude-a".into()), &home, &pane);
    assert_eq!(keys(&part, &home), "claude-b >claude-a claude-c last");
    part.leave();
    assert_eq!(keys(&part, &home), "claude-b >claude-a last");

    // One with a free reset to claim is not like the others, and neither is one that is open.
    home.usage.logins[2].to_claim = 1;
    assert_eq!(
        keys(&part, &home),
        "claude-b >claude-a claude-c claude-c last"
    );
    home.usage.logins[2].to_claim = 0;
    home.usage.logins[1].windows[0].left = 5;
    press(&mut part, &home, &pane, &[Code::Enter]);
    home.usage.logins[1].windows[0].left = 0;
    part.changed(&home, &pane);
    assert_eq!(part.step, Some(Step::Menu));
    assert!(keys(&part, &home).ends_with("claude-c last"));
}

// [usage.login]
#[test]
fn a_login_with_two_empty_limits_is_back_after_the_later_reset() {
    let mut home = drained();
    let logins = &mut home.usage.logins;
    // The week of the one resets first, and the five hours of the other.
    for (login, hours) in logins[1..].iter_mut().zip([[1, 4], [3, 2]]) {
        login.state = LoginState::Empty;
        for (window, hours) in login.windows.iter_mut().zip(hours) {
            (window.left, window.resets) = (0, Some(NOW + hours * HOUR));
        }
    }
    let says = [1, 2].map(|n| summary(&home.usage.logins[n], &home.usage.logins, &cx(76)));
    assert_eq!(says, ["Empty until 7:20pm", "Empty until 6:20pm"]);
    let (mut part, pane) = (Usage::default(), cx(76));
    part.enter(From::Above, &home, &pane);
    press(&mut part, &home, &pane, &[Code::Down]);
    let shown = text(&part.lines(&home, &pane));
    let shared = shown.lines().find(|line| line.contains("2×0")).unwrap();
    assert!(shared.contains(" 6:20pm "), "{shared}");
    let both = "Claude A 7:20pm · Claude C 6:20pm  Enter show each";
    assert_eq!(foot(&part, &home, 76), both);
    press(&mut part, &home, &pane, &[Code::Enter]);
    let shown = text(&part.lines(&home, &pane));
    let own = shown.lines().find(|line| line.contains(" 7:20pm "));
    assert!(own.is_some_and(|line| line.starts_with('>')), "{shown}");
    let own = foot(&part, &home, 76);
    assert!(own.contains(" · resets 7:20pm"), "{own}");
}

// [usage.line]
#[test]
fn a_client_can_reach_a_limit_with_most_of_its_week_left() {
    let mut home = one(|login| {
        login.windows[0].left = 80;
        login.windows[1].left = 10;
        login.day = Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR / 2,
            past: vec![100],
            ahead: vec![0],
        });
    });
    let login = &home.usage.logins[0];
    home.usage.clients.retain(|c| c.client == login.client);
    home.usage.outlook = Outlook::Depleted {
        at: NOW + HOUR / 2,
        resets: login.windows[1].resets,
        to_claim: 0,
    };
    home.usage.clients[0].left = Some(login.windows[0].left);
    home.usage.clients[0].outlook = home.usage.outlook;
    let part = Usage::default();
    assert_eq!(
        heading(&part, &home, 76),
        "◔ Usage  Claude 80% left, limit in 30m"
    );
    assert!(text(&part.lines(&home, &cx(48))).contains("↳5h [10%] empty in 30m"));
}

// [usage.line]
#[test]
fn a_five_hour_pause_does_not_say_that_the_week_is_empty() {
    let mut home = one(|login| {
        login.windows[1].left = 0;
        login.state = LoginState::Empty;
    });
    let login = &home.usage.logins[0];
    let paused = Outlook::Empty {
        resets: login.windows[1].resets,
        to_claim: 0,
    };
    home.usage.outlook = paused;
    home.usage
        .clients
        .retain(|client| client.client == login.client);
    let client = &mut home.usage.clients[0];
    client.outlook = paused;
    client.left = Some(login.windows[0].left);
    let part = Usage::default();
    assert_eq!(
        heading(&part, &home, 76),
        "◔ Usage  Claude 43% left, 5h limit until 5pm"
    );
    assert_eq!(heading(&part, &home, 40), "◔ Usage  Claude 43% 5h limit");
    let mut mixed = home.clone();
    let mut other = mixed.usage.logins[0].clone();
    other.id = "weekly".into();
    other.windows[0].left = 0;
    other.windows[0].resets = Some(NOW + 40 * 60);
    other.windows[1].left = 90;
    mixed.usage.logins.push(other);
    mixed.usage.clients[0].outlook = Outlook::Empty {
        resets: Some(NOW + 40 * 60),
        to_claim: 0,
    };
    assert_eq!(
        heading(&part, &mixed, 76),
        "◔ Usage  Claude 43% left, sessions wait for 40m"
    );
    mixed.usage.logins[0].state = LoginState::Kept;
    mixed.usage.logins[0].windows[1].left = 10;
    mixed.usage.clients[0].outlook = Outlook::Depleted {
        at: NOW,
        resets: Some(NOW + 40 * 60),
        to_claim: 0,
    };
    assert_eq!(
        heading(&part, &mixed, 76),
        "◔ Usage  Claude 43% left, reserved for missions"
    );
    for (n, offer) in [(1, "1 reset to claim"), (2, "2 resets to claim")] {
        home.usage.outlook = Outlook::Empty {
            resets: home.usage.logins[0].windows[1].resets,
            to_claim: n,
        };
        home.usage.clients[0].outlook = home.usage.outlook;
        assert_eq!(
            heading(&part, &home, 76),
            format!("◔ Usage  Claude 43% left, {offer}")
        );
    }
}

// [usage.login]
#[test]
fn the_five_hours_alone_are_never_taken_for_the_week() {
    let home = one(|login| {
        login.windows.remove(0);
        (login.windows[0].left, login.state) = (0, LoginState::Empty);
    });
    let login = &home.usage.logins[0];
    assert_eq!(
        summary(login, &[], &cx(76)),
        "At its 5-hour limit until 5pm"
    );
    let mut part = Usage::default();
    part.enter(From::Above, &home, &cx(120));
    let footer = foot(&part, &home, 120);
    assert!(footer.contains("5-hour limit"), "{footer}");
    assert_eq!(footer.matches("5pm").count(), 1, "{footer}");
    let row = Usage::default()
        .lines(&home, &cx(76))
        .into_iter()
        .find(|line| line.key == login.id)
        .unwrap()
        .text();
    assert!(row.contains("[0%] ready 5pm "), "{row}");
    // One with room shows them in its own row, once.
    let home = one(|login| {
        login.windows.remove(0);
        login.windows[0].left = 5;
        login.day = None;
    });
    let login = &home.usage.logins[0];
    assert_eq!(summary(login, &[], &cx(76)), "5% left, resets 5pm");
    let shown = text(&Usage::default().lines(&home, &cx(76)));
    assert_eq!(shown.matches("[5%]").count(), 1, "{shown}");
}

// [usage.line] [usage.login]
#[test]
fn an_evening_without_claude_says_when_it_is_back_and_what_goes_on() {
    let (part, home) = (Usage::default(), evening());
    for (width, words) in [
        (
            130,
            "Codex 23% left, limit ~10pm · Antigravity 94% left, limit ~Fri 6am · Claude 0% left, ready Mon 1pm",
        ),
        (80, "Codex 23% left · Antigravity 94% left · Claude 0% left"),
        (50, "Left  Cdx 23% · Agy 94% · Cld 0%"),
        (45, "Left Cdx 23% Agy 94% Cld 0%"),
    ] {
        assert_eq!(heading(&part, &home, width), format!("◔ Usage  {words}"));
    }
    assert_eq!(
        forecast::for_logins(&home.usage, NOW, 0).unwrap(),
        "Sessions may pause Fri 6am–Sun 5am"
    );
    let shown = text(&part.lines(&home, &cx(76)));
    let row = shown.lines().find(|line| line.contains("3×0")).unwrap();
    assert!(
        row.contains("[0%] ready Mon 1pm ") && row.ends_with(" 0"),
        "{shown}"
    );
    let mut home = home;
    let mut back_in = |seconds| {
        let mut clients = home.usage.clients.iter_mut();
        let claude = clients.find(|client| client.client == Client::Claude);
        claude.unwrap().outlook = Outlook::Empty {
            resets: Some(NOW + seconds),
            to_claim: 0,
        };
        home.clone()
    };
    // Today it gives the hour, as the login's row does.
    let soon = back_in(250 * 60);
    assert!(heading(&part, &soon, 130).ends_with("Claude 0% left, ready 7:30pm"));
    assert!(heading(&part, &soon, 45).ends_with("Cld 0%"));
    // A date alone wouldn't say that the client is empty.
    let home = back_in(9 * DAY);
    let mut dated = 0;
    for width in 24..=140 {
        let says = heading(&part, &home, width);
        let dates = says.matches("2 Jan").count();
        assert_eq!(says.matches("ready 2 Jan").count(), dates, "{width} {says}");
        dated += dates;
    }
    assert!(dated > 40, "{dated}");
}

fn month() -> HarnessQuotaHistory {
    use vapor_proto::pool_governor::{LimitOutcome, SessionLimitSummary};
    use vapor_proto::{AccountId, HarnessQuotaMark, ProviderKind, QuotaResetCause};
    let week = |login: &str, at, used| HarnessQuotaMark {
        account_id: AccountId(login.into()),
        provider: ProviderKind::Codex,
        kind: QuotaMarkKind::Reset,
        window: Some(QuotaWindowName::Weekly),
        group: None,
        observed_at_secs: at,
        previous_observed_at_secs: Some(at - 60),
        scheduled_reset_at_secs: Some(at),
        used_before: Some(BasisPoints(used)),
        used_after: Some(BasisPoints::ZERO),
        early_by_secs: None,
        cause: Some(QuotaResetCause::Observed),
    };
    let since = NOW - 30 * 24 * HOUR;
    let mut marks = vec![
        week("a", since - 1, 100),
        week("a", since, 8_100),
        week("a", NOW - WEEK, 10_000),
        week("b", NOW, 10_000),
        week("b", NOW + 1, 200),
    ];
    marks[2].cause = Some(QuotaResetCause::Claimed);
    HarnessQuotaHistory {
        generated_at_secs: NOW,
        since_secs: since,
        marks,
        summaries: Vec::new(),
        session_limits: Some(SessionLimitSummary {
            total: 31,
            went_on_without_you: 30,
            exceptions: vec![LimitException {
                session_id: "vapor-1-2".into(),
                task_id: Some("work-3".into()),
                seen_at_secs: NOW - 900,
                outcome: LimitOutcome::Stood,
            }],
        }),
    }
}

#[test]
fn only_login_weeks_with_a_reading_before_reset_count() {
    let mut history = month();
    let week = history.marks[1].clone();
    let mut short = week.clone();
    short.window = Some(QuotaWindowName::FiveHour);
    let mut model = week.clone();
    model.group = Some("model".into());
    let mut hit = week.clone();
    hit.kind = QuotaMarkKind::LimitReached;
    let mut invalid = week.clone();
    invalid.used_before = Some(BasisPoints(10_001));
    let mut unknown = week;
    unknown.used_before = None;
    history.marks = vec![short, model, hit, invalid, unknown];
    let summary = Month::from_history(history).unwrap();
    assert_eq!(
        summary.line,
        "Last 30 days: 31 limits, 30 went on without you"
    );
}

// [usage.actions]
#[test]
fn only_an_open_login_shows_the_month_and_tapping_a_limit_opens_its_session() {
    let mut home = busy();
    home.sessions[0].id = "work-3".into();
    home.sessions[0].title = "Paint".into();
    let (wake, events) = std::sync::mpsc::channel();
    let mut part = Usage::with_history(|| Some(month()), wake);
    for pane in [cx(40), cx(60), tall(80, 40)] {
        let login = Tap("login codex-a".into());
        assert!(!text(&part.lines(&home, &pane)).contains("Last 30 days"));
        part.tap(&login, &home, &pane);
        assert!(matches!(events.recv().unwrap(), Event::Learned));
        let lines = part.lines(&home, &pane);
        let words = lines.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        let summary = "Last 30 days: 31 limits, 30 went on without you. Weeks ended 94% used";
        assert!(words.contains(summary));
        if pane.width == 80 {
            assert!(lines.iter().any(|line| line.text() == summary));
        }
        let line = lines
            .iter()
            .find(|line| line.text().contains("No answer in 10 min"))
            .unwrap();
        assert!(line.text().contains("Paint"));
        assert_eq!(
            part.tap(line.tap.as_ref().unwrap(), &home, &pane),
            Did::And(Then::Ask(HomeRequest::Open {
                session: "work-3".into(),
                from: None,
                need: None,
            }))
        );
        part.tap(&login, &home, &pane);
    }
}

// [usage.actions] Opening a login with room must not offer to take it out of rotation.
#[test]
fn a_paused_login_is_only_a_recovery_case() {
    for width in [40, 60, 80] {
        let pane = cx(width);
        let home = one(|_| {});
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        press(&mut part, &home, &pane, &[Code::Enter]);
        let choices = pills(&part, &home, &pane);
        assert_eq!(choices[0], ">Read again");
        assert!(
            !choices
                .iter()
                .any(|s| s.contains("Hold") || s.contains("Pause") || s.contains("Resume"))
        );
    }
}

// [usage.login] [usage.actions] Room on the meter doesn't release a hold.
#[test]
fn a_paused_login_explains_its_bar_and_how_to_resume() {
    for width in [40, 60, 80] {
        let pane = cx(width);
        let mut home = one(|login| {
            login.state = LoginState::OnHold {
                until: None,
                reason: "saved for a review".into(),
            };
            login.sessions = 0;
            login.agents = Some(0);
            login.windows[0].resets = None;
            login.changed = None;
        });
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        let rows = part.lines(&home, &pane);
        let row = rows.iter().find(|line| line.key == "claude-b").unwrap();
        assert!(row.text().contains("paused"), "{}", row.text());
        assert!(row.left.iter().any(|piece| matches!(
            piece,
            Piece::Bar {
                tone: Tone::Dim,
                ..
            }
        )));
        assert_eq!(part.tap(row.tap.as_ref().unwrap(), &home, &pane), Did::Done);
        let lines = part.lines(&home, &pane);
        let detail = lines.iter().map(Line::text).collect::<Vec<_>>().join(" ");
        for word in ["new sessions", "Resume", "saved for a review", "43% left"] {
            assert!(detail.contains(word), "missing {word}: {detail}");
        }
        assert_eq!(pills(&part, &home, &pane)[0], ">Resume");
        assert_eq!(press(&mut part, &home, &pane, &[Code::Esc]), Did::Done);
        assert!(pills(&part, &home, &pane).is_empty());
        home.usage.logins[0].windows[0].left = 100;
        part.changed(&home, &pane);
        assert!(text(&part.lines(&home, &pane)).contains("paused"));
        assert_eq!(
            act(press(&mut part, &home, &pane, &[Code::Enter, Code::Enter])),
            LoginAct::Resume
        );
    }
}

#[test]
fn a_paused_login_explains_who_paused_it_when_known() {
    let pane = cx(80);
    let mut home = one(|login| {
        login.state = LoginState::OnHold {
            until: None,
            reason: String::new(),
        };
    });
    for (what, by, label) in [
        (Changed::Held, Some("s".into()), "paused by agent"),
        (Changed::Held, None, "paused by you"),
        (Changed::SignedIn, None, "paused in Vapor"),
    ] {
        home.usage.logins[0].changed = Some(Change { what, by, at: NOW });
        let shown = text(&Usage::default().lines(&home, &pane));
        assert!(shown.contains(label), "{shown}");
    }
}

#[test]
fn a_login_that_stopped_says_why_and_until_when() {
    let check = |word: &str, sentence: &str, change: fn(&mut Login)| {
        let home = one(change);
        let row = Usage::default()
            .lines(&home, &cx(76))
            .into_iter()
            .find(|line| line.key == "claude-b")
            .unwrap()
            .text();
        assert!(row.contains(word) && row.ends_with(" 5"), "{row}");
        assert_eq!(
            summary(&home.usage.logins[0], &home.usage.logins, &cx(76)),
            sentence
        );
    };
    check("3%/h", "43% left, resets Mon 1pm", |_| {});
    check(
        "[100%]",
        "100% left, and the week starts at its first use",
        |login| {
            login.speed = Some(0);
            (login.windows[0].left, login.windows[0].resets) = (100, None);
        },
    );
    check(
        "for missions",
        "43% left, resets Mon 1pm. Missions keep the last 10%, and a session uses it only \
         after you press Enter in it.",
        |login| login.state = LoginState::Kept,
    );
    check("ready Mon 1pm", "Empty until Mon 1pm", |login| {
        login.state = LoginState::Empty;
        login.windows[0].left = 0;
    });
    check(
        "ready 5pm",
        "At its 5-hour limit until 5pm. 43% of the week is left.",
        |login| {
            login.state = LoginState::Empty;
            login.windows[1].left = 0;
        },
    );
    // Its meters don't show the limit yet, so no time stands here.
    check(
        "at limit",
        "A session reached a limit. 43% of the week is left.",
        |login| login.state = LoginState::Empty,
    );
    check("at limit", "A session reached a limit", |login| {
        login.state = LoginState::Empty;
        login.windows.clear();
    });
    check("sign in", "Signed out. 43% expires Mon 1pm.", |login| {
        login.state = LoginState::SignedOut;
    });
    check(
        "paused",
        "Vapor skips this login for new sessions and automatic switches until Fri 9:20am. The reason was “the release”. 43% left, resets Mon 1pm.",
        |login| {
            login.state = LoginState::OnHold {
                until: Some(NOW + 18 * HOUR),
                reason: "the release.".into(),
            };
        },
    );
    check(
        "paused",
        "Vapor skips this login for new sessions and automatic switches until you choose Resume. 43% left, resets Mon 1pm.",
        |login| {
            login.state = LoginState::OnHold {
                until: None,
                reason: String::new(),
            };
        },
    );
    check(
        "standby",
        "43% left, resets Mon 1pm. Waiting for the shared sign-in.",
        |login| login.state = LoginState::Parked,
    );
    check("not read", "Vapor hasn't read it yet", |login| {
        login.state = LoginState::Unknown;
        login.windows.clear();
    });
    check("see why", "The folder is gone", |login| {
        login.state = LoginState::Unknown;
        login.trouble = Some("The folder is gone".into());
    });
}

#[test]
fn a_reset_more_than_a_week_away_is_a_date_at_every_width() {
    let home = one(|login| {
        login.windows[0].resets = Some(NOW + 8 * 24 * HOUR);
        // It loses so little that it reaches the reset.
        login.week = Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR,
            past: vec![431],
            ahead: vec![430; 3],
        });
    });
    for width in [33, 48, 76] {
        let part = Usage::default();
        let row = part
            .lines(&home, &cx(width))
            .into_iter()
            .find(|line| line.key == "claude-b")
            .unwrap()
            .text();
        let preview = text(&part.preview("claude-b", &home, &cx(width)));
        assert!(preview.contains("1 Jan"), "{width} cells: {preview}");
        if width >= 48 {
            assert!(row.contains("resets 1 Jan"), "{width} cells: {row}");
        }
    }
}

// [usage.login]
#[test]
fn a_reset_across_midnight_keeps_its_day_as_the_countdown_ends() {
    let home = one(|login| {
        login.windows[0].resets = Some(NOW + HOUR - 1);
        login.week = Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR,
            past: vec![430],
            ahead: vec![1_000],
        });
    });
    let pane = Cx {
        utc_offset: 8 * 3600,
        ..tall(48, 4)
    };
    let rows = text(&Usage::default().lines(&home, &pane));
    assert!(rows.contains("resets Fri"), "{rows}");
}

#[test]
fn a_speed_says_only_what_has_been_measured() {
    let mut home = one(|_| {});
    let mut says = |speed, usual_speed| {
        let login = &mut home.usage.logins[0];
        (login.speed, login.usual_speed) = (speed, usual_speed);
        let lines = details(&home.usage.logins[0], &home, &cx(60), 60);
        lines[0]
            .text()
            .split_once(" · ")
            .map(|(_, rate)| rate.to_owned())
    };
    assert_eq!(says(None, None), None, "a new login");
    let mut check = |speed, usual, words: &str| {
        assert_eq!(says(Some(speed), usual).as_deref(), Some(words));
    };
    check(0, None, "No usage in 3h");
    check(30, None, "3%/h over 3h");
    check(0, Some(0), "No usage in 2 days");
    check(0, Some(20), "none over 3h · 2%/h over 2 days");
}

// [usage.login]
#[test]
fn what_a_login_says_breaks_at_a_comma_where_that_takes_no_more_rows() {
    let home = one(|_| {});
    let rows = details(&home.usage.logins[0], &home, &cx(33), 33);
    assert_eq!(rows[0].text(), "5 agents · 3%/h over 3h");
    assert_eq!(rows[1].text(), "2%/h over 2 days");
    let says = "one two three four, five six seven, eight nine ten";
    let rows = [
        ("one two three four, five".into(), Join::Line),
        ("six seven, eight nine ten".into(), Join::Space),
    ];
    assert_eq!(phrases(says, 26), rows);
}

#[test]
fn an_old_reading_shows_its_age_in_place_of_a_speed_and_a_forecast() {
    let mut home = one(|login| {
        let separate = &mut login.windows[2];
        separate.families.push(separate.only.take().unwrap());
        separate.speed = Some(70);
        login.week = Some(vapor_proto::home::Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR,
            past: vec![430],
            ahead: vec![200, 0],
        });
        login.trouble = Some("Claude Code took over 20 seconds".into());
    });
    // A reading that failed changes nothing as long as the last one is new.
    let says = |home: &Home| summary(&home.usage.logins[0], &home.usage.logins, &cx(76));
    // At 23 percentage points per hour, the last 20 take about 52 minutes.
    let fresh = "43% left, resets Mon 1pm. Empty in ~1h 50m.";
    assert_eq!(says(&home), fresh);
    let preview = |home: &Home| text(&Usage::default().preview("claude-b", home, &cx(48)));
    assert!(preview(&home).contains("7%/h"));
    let login = &mut home.usage.logins[0];
    login.read = Some(NOW - LATE);
    assert_eq!(says(&home), fresh);
    home.usage.logins[0].read = Some(NOW - 42 * 60);
    assert_eq!(
        says(&home),
        "43% left 42m ago, resets Mon 1pm. Claude Code took over 20 seconds."
    );
    let row = text(&Usage::default().lines(&home, &cx(48)));
    assert!(
        row.contains("[43%] read 42m ago") && !row.contains("%/h"),
        "{row}"
    );
    let preview = preview(&home);
    assert!(
        preview.contains("5 agents") && !preview.contains("%/h"),
        "{preview}"
    );
}

// [usage.login]
#[test]
fn the_five_hours_have_a_row_of_their_own_while_they_end_before_the_week() {
    let shown = |change: fn(&mut Login)| {
        let lines = text(&Usage::default().lines(&one(change), &cx(48)));
        let row = lines.lines().find(|line| line.contains("↳5h"));
        row.unwrap_or_default().trim().to_owned()
    };
    assert_eq!(shown(|_| {}), "", "62% are enough until 5pm");
    let little = shown(|login| login.windows[1].left = 14);
    assert_eq!(little, "↳5h [14%] resets 5pm");
    let fast = shown(|login| {
        login.windows[1].left = 40;
        login.day = Some(vapor_proto::home::Curve {
            refills: Vec::new(),
            read: NOW,
            step: HOUR / 2,
            past: vec![400],
            ahead: vec![200, 0],
        });
    });
    assert_eq!(fast, "↳5h [40%] empty ~4pm");
    // At the limit, the row of the login says until when.
    let row = shown(|login| {
        login.state = LoginState::Empty;
        login.windows[1].left = 0;
    });
    assert_eq!(row, "");
}

#[test]
fn a_reset_that_waits_for_the_person_has_a_row_of_its_own() {
    let shown = |change: fn(&mut Login)| {
        let home = one(change);
        let lines = text(&Usage::default().lines(&home, &cx(48)));
        let row = lines.lines().find(|line| line.contains("Free reset"));
        row.unwrap_or_default().to_owned()
    };
    assert_eq!(shown(|_| {}), "", "Vapor claims this one, and it stays");
    assert_eq!(
        shown(|login| login.claim_by = Some(NOW + 18 * HOUR)),
        "     ↳ Free reset until Fri 9:20am",
        "Vapor claims this one soon"
    );
    assert_eq!(
        shown(|login| {
            login.claims_itself = false;
            login.claim_by = Some(NOW + 18 * HOUR);
        }),
        "     ↳ Free reset, use it by Fri 9:20am"
    );
    assert_eq!(
        shown(|login| {
            login.claims_itself = false;
            login.claim_by = Some(NOW + 44 * 60);
        }),
        "     ↳ Free reset, use it within 44m"
    );
    assert_eq!(
        shown(|login| (login.claims_itself, login.claim_by) = (false, None)),
        "     ↳ Free reset on offer"
    );
    let home = one(|login| {
        login.claims_itself = false;
        login.claim_by = Some(NOW + 18 * HOUR);
    });
    let phone = text(&Usage::default().lines(&home, &cx(26)));
    assert!(phone.contains("\n ↳ Free reset by Fri 9:20am\n"), "{phone}");
}

// [usage.actions]
#[test]
fn a_login_opens_with_what_gets_it_going_again_first() {
    let offers = |change: fn(&mut Login)| {
        let home = one(change);
        let mut part = Usage::default();
        part.enter(From::Above, &home, &cx(76));
        press(&mut part, &home, &cx(76), &[Code::Enter]);
        pills(&part, &home, &cx(76)).join(", ")
    };
    assert_eq!(
        offers(|_| {}),
        ">Read again, Claim a reset…, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| login.state = LoginState::SignedOut),
        ">Sign in again…, Read again, Remove…"
    );
    assert_eq!(
        offers(|login| login.state = LoginState::OnHold {
            until: None,
            reason: String::new()
        }),
        ">Resume, Read again, Claim a reset…, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| login.state = LoginState::Parked),
        ">Make active…, Read again, Claim a reset…, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| login.state = LoginState::Empty),
        ">Claim a reset…, Read again, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| {
            login.read = Some(NOW - HOUR);
            (login.to_claim, login.sign_in_expires) = (0, None);
        }),
        ">Read again, Remove…"
    );
}

// [usage.actions]
#[test]
fn antigravity_profiles_start_a_private_sign_in_then_offer_a_default() {
    for width in [30, 40, 60, 80, 120] {
        let mut home = crate::sample::eleven();
        let id = "antigravity-noa";
        let pane = cx(width);
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        part.tap(&Tap(format!("login {id}")), &home, &pane);
        let shown = |part: &Usage, home: &Home| {
            part.lines(home, &pane)
                .iter()
                .map(Line::text)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let before = shown(&part, &home);
        assert!(
            before.contains("mia@example.com uses the shared sign-in"),
            "{before}"
        );
        let actions = pills(&part, &home, &pane);
        assert_eq!(actions[..2], [">Sign in privately…", "Make active…"]);
        let tap = |part: &Usage, home: &Home, label: &str| {
            part.lines(home, &pane)
                .iter()
                .flat_map(|line| &line.left)
                .find_map(|piece| match piece {
                    Piece::Text { text, tap, .. } if text.trim() == label => tap.clone(),
                    _ => None,
                })
                .unwrap()
        };
        let stale = tap(&part, &home, "Make active…");
        let again = press(&mut part, &home, &pane, &[Code::Enter]);
        assert_eq!(
            asks(again),
            HomeRequest::Login {
                id: id.into(),
                act: LoginAct::SignInPrivately
            }
        );
        assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
        let login = the(&mut home, id);
        login.state = LoginState::Ready;
        login.antigravity.as_mut().unwrap().slot = None;
        part.changed(&home, &pane);
        assert_eq!(part.tap(&stale, &home, &pane), Did::Done);
        assert!(!shown(&part, &home).contains("Make active"));
        assert!(shown(&part, &home).contains("Private sign-in"));
        let choose = tap(&part, &home, "Set default…");
        let request = asks(part.tap(&choose, &home, &pane));
        assert_eq!(
            request,
            HomeRequest::Login {
                id: id.into(),
                act: LoginAct::SetDefault
            }
        );
        the(&mut home, id).antigravity.as_mut().unwrap().default = true;
        part.changed(&home, &pane);
        assert_eq!(part.tap(&choose, &home, &pane), Did::Done);
        assert!(shown(&part, &home).contains("Antigravity default"));
        assert!(!shown(&part, &home).contains("Set default"));
    }
}

// [usage.actions]
#[test]
fn antigravity_profiles_recheck_the_highlight_when_the_shared_sign_in_changes() {
    use ExclusiveSlotState::{Parked, Switching};
    let mut home = crate::sample::nine();
    let id = "antigravity-mia";
    home.usage.logins.retain(|login| login.id == id);
    let mut part = Usage::default();
    let pane = tall(48, 40);
    part.enter(From::Above, &home, &pane);
    press(&mut part, &home, &pane, &[Code::Enter, Code::Right]);
    assert!(text(&part.preview(id, &home, &pane)).contains("Shared sign-in"));
    assert_eq!(pills(&part, &home, &pane)[1], ">Set default…");
    let login = the(&mut home, id);
    login.state = LoginState::Parked;
    login.antigravity.as_mut().unwrap().slot = Some(Parked);
    part.changed(&home, &pane);
    let reading = HomeRequest::Login {
        id: id.into(),
        act: LoginAct::ReadAgain,
    };
    assert_eq!(
        asks(press(&mut part, &home, &pane, &[Code::Enter])),
        reading
    );
    part.reply_to(&reading, HomeReply::Done, &home, &pane);
    let again = press(&mut part, &home, &pane, &[Code::Left, Code::Enter]);
    let change = HomeRequest::Login {
        id: id.into(),
        act: LoginAct::MakeActive,
    };
    assert_eq!(asks(again), change);
    the(&mut home, id).antigravity.as_mut().unwrap().slot = Some(Switching);
    part.changed(&home, &pane);
    assert_eq!(pills(&part, &home, &pane), [">Read again", "Remove…"]);
    let preview = part
        .preview(id, &home, &pane)
        .iter()
        .map(Line::text)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(preview.contains("Changing the shared sign-in"), "{preview}");
    // A screen connected to an earlier daemon has only its original actions.
    part.reply_to(&change, HomeReply::Done, &home, &pane);
    the(&mut home, id).antigravity = None;
    part.changed(&home, &pane);
    press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(
        pills(&part, &home, &pane),
        [">Make active…", "Read again", "Remove…"]
    );
}

#[test]
fn an_open_login_says_everything_about_it() {
    let (mut part, mut home) = (Usage::default(), one(|_| {}));
    home.sessions.truncate(3);
    let pane = cx(76);
    assert_eq!(
        part.tap(&Tap("login claude-b".into()), &home, &pane),
        Did::Done
    );
    assert!(
        part.open(),
        "a small screen has no room for it beside the others"
    );
    let alone = Cx { room: None, ..pane };
    assert_eq!(
        text(&part.lines(&home, &alone)[2..]),
        "     Claude B  Claude Max 20x
     5 agents · 3%/h over 3h · 2%/h over 2 days
     43% left, resets Mon 1pm
      Read again    Claim a reset…    Sign in again…    Remove…

     5 hours     62% left, resets 5pm
     Fable week  empty, resets Mon 1pm
     Free reset  1 until 3 Jan. Vapor claims it when this login is empty.
     Read        2m ago
     Sign-in     expires Tue 3pm
     Signed in   2d ago, by you

     ● Fix the flaky upload test  Opus high   2m
     ? Add rate limits to the public API  Opus high   3m

  Add a login…    F4 Settings"
    );
    // Beside a preview, that says the rest, and the pane has room for what can be done.
    let beside = tall(48, 40);
    part.close();
    part.tap(&Tap("login claude-b".into()), &home, &beside);
    assert!(!part.open());
    let lines = part.lines(&home, &beside);
    let under: Vec<_> = lines.iter().filter(|line| line.indent == 4).collect();
    assert_eq!(under.len(), 2, "{}", text(&lines));
    assert!(under.iter().all(|line| line.text().contains("again")));
}

// [screen.fast] [usage.actions]
#[test]
fn wrapped_choices_keep_the_login_highlight_on_redraw() {
    let (mut part, home, pane) = (Usage::default(), one(|_| {}), cx(30));
    part.enter(From::Above, &home, &pane);
    press(&mut part, &home, &pane, &[Code::Enter]);
    let stack = Stack {
        parts: vec![(Which::Usage, part.lines(&home, &pane))],
        open: true,
        ..Stack::default()
    };
    for rows in 1..=16 {
        for offset in [0, 1, 7] {
            let mut scroll = Scroll {
                offset,
                ..Scroll::default()
            };
            let first = stack.clone().place(33, rows, &mut scroll);
            assert_eq!(
                first,
                stack.clone().place(33, rows, &mut scroll),
                "33x{rows} at offset {offset}"
            );
        }
    }
}

// [screen.rows] [usage.actions]
#[test]
fn wrapped_choices_follow_the_login_menu_and_the_add_buttons() {
    let (mut part, home, pane) = (Usage::default(), one(|_| {}), cx(30));
    part.enter(From::Above, &home, &pane);
    press(&mut part, &home, &pane, &[Code::Enter]);
    let mut key = |code| press(&mut part, &home, &pane, &[code]);
    assert_eq!(key(Code::Down), Did::Done);
    assert_eq!(key(Code::Up), Did::Done);
    assert_eq!(
        pills(&part, &home, &pane).first().map(String::as_str),
        Some(">Read again")
    );
    part.close();
    part.enter(From::Below, &home, &pane);
    press(&mut part, &home, &pane, &[Code::Enter]);
    // A resize changes which login starts the next row.
    assert_eq!(press(&mut part, &home, &cx(48), &[Code::Down]), Did::Pass);
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down]), Did::Done);
    assert_eq!(part.on, Some(Act::Add(Client::Grok)));
    assert_eq!(press(&mut part, &home, &pane, &[Code::Up]), Did::Done);
    assert_eq!(part.on, Some(Act::Add(Client::Claude)));
    let pane = cx(28);
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down]), Did::Done);
    assert_eq!(part.on, Some(Act::Add(Client::Antigravity)));
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down]), Did::Pass);
    assert_eq!(press(&mut part, &home, &pane, &[Code::Up]), Did::Done);
    assert_eq!(part.on, Some(Act::Add(Client::Claude)));
}

#[test]
fn a_claim_and_a_removal_ask_first() {
    let (mut part, home, pane) = (Usage::default(), one(|_| {}), cx(90));
    part.enter(From::Above, &home, &pane);
    let shown = |part: &Usage| text(&part.lines(&home, &pane));
    press(
        &mut part,
        &home,
        &pane,
        &[Code::Enter, Code::Right, Code::Enter],
    );
    let question = "Claim a reset? The week goes back to 100%, and the 43% that is left is gone.";
    assert!(shown(&part).contains(question), "{}", shown(&part));
    assert_eq!(pills(&part, &home, &pane), [">Claim it", "Not now"]);
    // The words have to be on screen for a moment before Enter counts.
    let lines = part.lines(&home, &pane);
    assert_eq!(lines.iter().filter(|line| line.asks).count(), 2);
    press(&mut part, &home, &pane, &[Code::Right, Code::Enter]);
    assert_eq!(pills(&part, &home, &pane)[0], ">Read again");
    press(&mut part, &home, &pane, &[Code::Right, Code::Enter]);
    let claim = press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(act(claim), LoginAct::ClaimReset);
    assert_eq!(pills(&part, &home, &pane), [">Claiming…", "Not now"]);
    // The same request goes out once.
    assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);

    part.close();
    let to_the_last = [Code::Enter, Code::Right, Code::Right, Code::Right];
    press(&mut part, &home, &pane, &to_the_last);
    press(&mut part, &home, &pane, &[Code::Enter]);
    let question = "Remove Claude B? Its sign-in and settings folder stay on this machine.";
    assert!(shown(&part).contains(question), "{}", shown(&part));
    let remove = asks(press(&mut part, &home, &pane, &[Code::Enter]));
    let used = HomeReply::Refused {
        why: Refusal::InUse,
        say: "2 sessions are using it. Remove it anyway?".into(),
    };
    assert_eq!(part.reply_to(&remove, used, &home, &pane), Did::Done);
    assert!(shown(&part).contains("2 sessions are using it. Remove it anyway?"));
    assert_eq!(pills(&part, &home, &pane), [">Remove anyway", "Keep"]);
    let remove = press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(act(remove), LoginAct::Remove { anyway: true });
}

/// Three logins of Claude: A gives its files, and B and C have what `change` says.
fn sharing(b: Files, c: Files) -> Home {
    let mut home = busy();
    home.usage
        .logins
        .retain(|login| login.client == Client::Claude);
    for (id, files) in [("claude-a", Files::Own), ("claude-b", b), ("claude-c", c)] {
        let login = home.usage.logins.iter_mut().find(|l| l.id == id).unwrap();
        login.uses = Some(Uses {
            files,
            first: (id != "claude-a").then(|| "claude-a".into()),
            waits: false,
        });
    }
    home
}

fn the<'a>(home: &'a mut Home, id: &str) -> &'a mut Login {
    let mut logins = home.usage.logins.iter_mut();
    logins.find(|login| login.id == id).unwrap()
}

/// What the page of this login says beside “Uses”, in one line.
fn row_about_files(id: &str, home: &Home, cx: &Cx) -> String {
    let mut part = Usage::default();
    part.tap(&Tap(format!("login {id}")), home, cx);
    let page = text(&part.lines(home, cx));
    let rows = page.lines().map(str::trim_start);
    let rows = rows.skip_while(|row| !row.starts_with("Uses ")).enumerate();
    let own = |(n, row): &(usize, &str)| *n == 0 || !row.is_empty() && !row.contains("  ");
    let rows = rows
        .take_while(own)
        .map(|(_, row)| row.trim_start_matches("Uses ").trim());
    rows.collect::<Vec<_>>().join(" ")
}

#[test]
fn a_login_says_whose_instructions_and_tools_it_has() {
    let mut home = sharing(Files::Shared, Files::Separate);
    for width in [40, 60, 80, 120] {
        let says = |id: &str| row_about_files(id, &home, &cx(width));
        assert_eq!(says("claude-a"), "its own instructions and tools");
        assert_eq!(says("claude-b"), "the instructions and tools of Claude A");
        let alone = "its own instructions and tools. Shared guidance is off. No session moves here or away.";
        assert_eq!(says("claude-c"), alone);
    }
    // Vapor doesn't have the first login any more, and this one waits for a session.
    let uses = the(&mut home, "claude-b").uses.as_mut().unwrap();
    (uses.first, uses.waits) = (Some("~/.claude".into()), true);
    let says = "the instructions and tools of ~/.claude once no session runs here";
    assert_eq!(row_about_files("claude-b", &home, &cx(80)), says);
    the(&mut home, "claude-b").uses = None;
    assert_eq!(row_about_files("claude-b", &home, &cx(80)), "");
}

#[test]
fn keeping_a_login_separate_and_sharing_it_ask_first() {
    let home = sharing(Files::Shared, Files::Separate);
    for width in [40, 60, 80, 100] {
        let pane = cx(width);
        let open = |id: &str| {
            let mut part = Usage::default();
            part.tap(&Tap(format!("login {id}")), &home, &pane);
            part
        };
        let answer = |part: &mut Usage, pill: &str, question: &str, yes: &str| {
            let at = pills(part, &home, &pane)
                .iter()
                .position(|p| p.trim_start_matches('>') == pill);
            press(part, &home, &pane, &vec![Code::Right; at.unwrap()]);
            press(part, &home, &pane, &[Code::Enter]);
            let shown = part.lines(&home, &pane);
            let asks = shown.iter().filter(|line| line.asks).map(Line::text);
            let asks = asks.collect::<Vec<_>>().join(" ");
            assert!(asks.starts_with(question), "{asks}");
            assert_eq!(
                pills(part, &home, &pane),
                [format!(">{yes}"), "Not now".to_owned()]
            );
            self::asks(press(part, &home, &pane, &[Code::Enter]))
        };
        let ask = |id: &str, act| HomeRequest::Login { id: id.into(), act };

        let mut part = open("claude-b");
        let question = "Keep Claude B separate? Shared guidance and automatic switches stop here. It gets its \
                    own instructions and tools back.";
        let separate = answer(&mut part, "Keep separate…", question, "Keep separate");
        assert_eq!(separate, ask("claude-b", LoginAct::KeepSeparate));
        // Afterwards the page says what changed.
        assert_eq!(
            part.reply_to(&separate, HomeReply::Done, &home, &pane),
            Did::Done
        );
        assert_eq!(part.step, Some(Step::Menu));

        let question = "Keep Claude A separate? Shared guidance and automatic switches stop here. Claude B \
                    gets its own instructions and tools back.";
        answer(
            &mut open("claude-a"),
            "Keep separate…",
            question,
            "Keep separate",
        );

        let mut part = open("claude-c");
        assert!(!pills(&part, &home, &pane).contains(&"Keep separate…".to_owned()));
        let question = "Use the instructions and tools of Claude A? Vapor saves Claude C’s files in \
                    before-sharing. Shared guidance and automatic switches resume.";
        let share = answer(&mut part, "Share…", question, "Share");
        assert_eq!(share, ask("claude-c", LoginAct::Share));
    }
}

#[test]
fn a_new_login_says_what_it_shares_with_one_thing_to_press() {
    let mut home = sharing(Files::Shared, Files::Shared);
    home.usage.curve = None;
    let added = |at| Change {
        what: Changed::Added,
        by: None,
        at,
    };
    the(&mut home, "claude-b").changed = Some(added(NOW - HOUR));
    the(&mut home, "claude-c").changed = Some(added(NOW - 25 * HOUR));
    let list = |home: &Home, width| {
        let shown = text(&Usage::default().lines(home, &cx(width)));
        assert!(shown.matches("Keep separate").count() < 2, "{shown}");
        let rows = shown.lines().map(str::to_owned);
        let rows = rows.skip_while(|row| !row.contains(" clb ")).skip(1);
        rows.take_while(|row| !row.contains(" cla "))
            .collect::<Vec<_>>()
    };
    let long = "     ↳ Uses your instructions and tools  Keep separate";
    assert_eq!(list(&home, 60), [long]);
    // Beside the curve of all logins the rows are short, too.
    for width in [48, 80, 120] {
        let short = "     ↳ Uses your instructions  Keep separate";
        assert_eq!(list(&home, width), [short]);
    }
    let phone = ["     ↳ Uses your instructions", "      Keep separate"];
    assert_eq!(list(&home, 40), phone);
    let mut part = Usage::default();
    let tap = Tap("separate claude-b".into());
    let request = asks(part.tap(&tap, &home, &cx(80)));
    let act = LoginAct::KeepSeparate;
    let id = "claude-b".to_owned();
    assert_eq!(request, HomeRequest::Login { id, act });
    the(&mut home, "claude-b").uses.as_mut().unwrap().files = Files::Separate;
    assert!(list(&home, 80).is_empty());

    // It went away while the person pressed, and another login has its row.
    home.usage.logins.retain(|login| login.id != "claude-b");
    let late = asks(Usage::default().tap(&tap, &home, &cx(80)));
    assert_eq!(late, request);
}

#[test]
fn a_session_starts_on_a_separate_login_from_its_page() {
    let home = sharing(Files::Separate, Files::Own);
    let mut part = Usage::default();
    part.tap(&Tap("login claude-b".into()), &home, &cx(76));
    assert_eq!(pills(&part, &home, &cx(76))[0], ">New session");
    let start = press(&mut part, &home, &cx(76), &[Code::Enter]);
    let chosen = Tap(Hit::Login("claude-b".into()).tap());
    assert_eq!(start, Did::And(Then::Tap(Which::Prompt, chosen)));
    // Vapor picks the other ones by itself, and this one is empty.
    let shown = |home: &Home, id: &str| {
        let mut part = Usage::default();
        part.tap(&Tap(format!("login {id}")), home, &cx(76));
        pills(&part, home, &cx(76)).join(", ")
    };
    assert!(!shown(&home, "claude-a").contains("New session"));
    let mut empty = home.clone();
    the(&mut empty, "claude-b").state = LoginState::Empty;
    assert!(!shown(&empty, "claude-b").contains("New session"));
}

/// Vapor starts none there by itself, and it says that such a session costs money.
#[test]
fn a_session_starts_on_a_login_billed_per_token_from_its_page() {
    let paid = |state| one(|login| (login.by_name, login.state) = (true, state));
    // Claude Code gives no reading for such a login, and Codex one without limits.
    for state in [LoginState::Unknown, LoginState::Ready] {
        let home = paid(state);
        for width in [40, 80, 120] {
            let mut part = Usage::default();
            part.tap(&Tap("login claude-b".into()), &home, &cx(width));
            let page = text(&part.lines(&home, &cx(width)));
            let page = page.split_whitespace().collect::<Vec<_>>().join(" ");
            let cost = "Cost each token can cost money, because this login shows no limits. No \
                        session starts or moves here by itself.";
            assert!(page.contains(cost), "{page}");
            assert_eq!(pills(&part, &home, &cx(width))[0], ">New session");
            let start = press(&mut part, &home, &cx(width), &[Code::Enter]);
            let chosen = Tap(Hit::Login("claude-b".into()).tap());
            assert_eq!(start, Did::And(Then::Tap(Which::Prompt, chosen)));
        }
    }
}

#[test]
fn an_answer_closes_the_login_and_a_refusal_says_why() {
    let (mut part, home, pane) = (
        Usage::default(),
        one(|login| {
            login.state = LoginState::OnHold {
                until: None,
                reason: String::new(),
            }
        }),
        cx(76),
    );
    part.enter(From::Above, &home, &pane);
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "That login is gone.".into(),
    };
    let resume = asks(press(&mut part, &home, &pane, &[Code::Enter; 2]));
    let say = Did::And(Then::Say("That login is gone.".into()));
    assert_eq!(part.reply_to(&resume, refused.clone(), &home, &pane), say);
    assert_eq!(
        pills(&part, &home, &pane)[0],
        ">Resume",
        "the person can try again"
    );
    let resume = asks(press(&mut part, &home, &pane, &[Code::Enter]));
    assert_eq!(
        part.reply_to(&resume, HomeReply::Done, &home, &pane),
        Did::Done
    );
    assert!(!part.open() && pills(&part, &home, &pane).is_empty());

    // After a new reading the numbers are what the person looks at.
    let read = asks(press(
        &mut part,
        &home,
        &pane,
        &[Code::Enter, Code::Right, Code::Enter],
    ));
    assert_eq!(pills(&part, &home, &pane)[1], ">Reading…");
    assert_eq!(
        part.reply_to(&read, HomeReply::Done, &home, &pane),
        Did::Done
    );
    assert_eq!(pills(&part, &home, &pane)[1], ">Read again");
    // Someone who went on isn't pulled back.
    let read = asks(press(&mut part, &home, &pane, &[Code::Enter]));
    press(&mut part, &home, &pane, &[Code::Down]);
    assert_eq!(part.reply_to(&read, refused, &home, &pane), say);
    assert_eq!(part.at, Row::Last);
}

#[test]
fn the_last_row_adds_a_login_and_opens_the_settings() {
    let (mut part, mut home, pane) = (Usage::default(), busy(), cx(76));
    part.enter(From::Below, &home, &pane);
    let last = |part: &Usage, home: &Home| {
        let lines = text(&part.lines(home, &pane));
        lines.lines().last().unwrap().to_owned()
    };
    assert_eq!(last(&part, &home), "> Add a login…    F4 Settings");
    press(&mut part, &home, &pane, &[Code::Enter]);
    let adding = text(&part.lines(&home, &pane));
    assert!(
        adding.contains("> Claude    Codex    Antigravity"),
        "{adding}"
    );
    assert!(adding.contains("vapor connections add"), "{adding}");
    let add = asks(press(&mut part, &home, &pane, &[Code::Right, Code::Enter]));
    let client = Client::Codex;
    assert_eq!(add, HomeRequest::AddLogin { client });
    assert!(text(&part.lines(&home, &pane)).contains("Opening…"));
    assert_eq!(
        part.reply_to(&add, HomeReply::Done, &home, &pane),
        Did::Done
    );
    assert_eq!(last(&part, &home), "> Add a login…    F4 Settings");

    // An earlier daemon has no settings to show.
    home.settings = Settings::default();
    assert_eq!(last(&part, &home), "> Add a login…");
}

// [usage.actions]
#[test]
fn every_subscription_can_be_added_at_every_width() {
    let home = busy();
    for width in [30, 40, 60, 80] {
        let pane = cx(width);
        for (index, client) in Client::ALL
            .into_iter()
            .filter(|c| c.provider().is_some())
            .enumerate()
        {
            let mut part = Usage::default();
            part.enter(From::Below, &home, &pane);
            press(&mut part, &home, &pane, &[Code::Enter]);
            let shown = text(&part.lines(&home, &pane));
            assert!(
                shown.contains(client.name()),
                "{width}: {client:?}\n{shown}"
            );
            press(&mut part, &home, &pane, &vec![Code::Right; index]);
            assert_eq!(
                asks(press(&mut part, &home, &pane, &[Code::Enter])),
                HomeRequest::AddLogin { client }
            );
        }
    }
}

/// The settings, opened from the last row as somebody does it.
fn settings(home: &Home, cx: &Cx) -> Usage {
    let mut part = Usage::default();
    part.enter(From::Below, home, cx);
    press(&mut part, home, cx, &[Code::Right, Code::Enter]);
    assert!(part.open());
    part
}

/// The names in the settings.
fn listed(part: &Usage, home: &Home) -> Vec<String> {
    crate::settings::tests::listed(&part.lines(home, &cx(48)))
}

fn selected_setting(part: &Usage, home: &Home) -> String {
    listed(part, home)
        .into_iter()
        .find(|row| row.starts_with("> "))
        .unwrap()
}

fn set(setting: Setting, on: bool) -> HomeRequest {
    HomeRequest::Set {
        to: [(setting, on)].into(),
        quality: None,
        local_model: None,
        confirm: false,
    }
}

// [settings.now]
#[test]
fn the_settings_take_the_place_of_the_logins() {
    let (home, pane) = (busy(), cx(50));
    let mut part = settings(&home, &pane);
    let alone = Cx { room: None, ..pane };
    // The shortest list keeps the approval, local model, session closing, and summary notices.
    assert_eq!(
        text(&part.lines(&home, &alone)),
        ">N   New sessions
 R  Review setup   L  Local models

 Vapor does these without asking.
 [✓] Claim usage resets
 [✓] Approve routine permissions
     Pushes and deploys go through. Money,
     secrets, and big deletions need you.
 [✓] Continue incomplete turns
 [✓] Switch logins at usage limits
   [✓] Also switch to another client
 [✓] Focus Needs you when idle
 [✓] Questions below their session
 [✓] Session details in Rex
 [✓] Run Vapor Shepherd
     Removes merged worktrees after 7 days.
 [✓] Scale missions  Use spare weekly quota.
 [ ] Local question hints
     Send question lines to local Ollama.
 [ ] Close finished sessions
     After one idle minute in a background Rex
     pane. Done shows the same reply from the
     saved conversation.
 [✓] Summarize sessions
     Send chats, including Grok, to Claude,
     Codex, or Antigravity. Max $0.20/day.
   [ ] Local session summaries
       Write summaries in local Ollama.
 [✓] Renew sign-ins"
    );
    // The heading says how they work, and the last row what the highlighted one does.
    let heading = |width: u16| {
        let head = part.head(&home, &cx(width)).unwrap();
        let name = Token::new(Tone::Name, head.name);
        let words = Foot {
            left: [name].into_iter().chain(head.left).collect(),
            right: head.right,
        };
        crate::settings::tests::foot(words, Head::room(width) - 2)
    };
    let words = "Settings · Changes apply at once  Esc close";
    assert_eq!(heading(50), words);
    assert_eq!(heading(37), "Settings  Esc close");
    let foot = |part: &Usage, cx: &Cx| crate::settings::tests::foot(part.foot(&home, cx), cx.width);
    assert_eq!(foot(&part, &alone), "Choose models and effort.  ↵ open");
    press(&mut part, &home, &pane, &[Code::Down, Code::Down]);
    assert_eq!(
        foot(&part, &alone),
        "Free ones only, never paid ones.  ↵ off"
    );
    // With more rows, the list has that sentence itself, and the last row goes on from there.
    let more = Cx { rows: 39, ..alone };
    assert!(text(&part.lines(&home, &more)).contains("\n     Free ones only, never paid ones.\n"));
    let then = "Claimed at a limit, or before they expire.  ↵ off";
    assert_eq!(foot(&part, &more), then);
    // The logins have their own.
    let logins = Usage::default();
    assert_eq!(logins.head(&home, &pane).unwrap().name, "Usage");
    assert_eq!(foot(&logins, &pane), "Enter add a login");
    // Esc and the heading go back to the pill that opened them.
    let back = |part: &Usage| {
        let lines = part.lines(&home, &pane);
        assert!(!part.open());
        let last = lines.iter().find(|line| line.marked).unwrap();
        let on = last.left.iter().find_map(|piece| match piece {
            Piece::Text { text, tone, .. } if *tone == Tone::On => Some(text.clone()),
            _ => None,
        });
        assert_eq!(on.as_deref(), Some(" F4 Settings "));
    };
    assert_eq!(press(&mut part, &home, &pane, &[Code::Esc]), Did::Done);
    back(&part);
    let mut part = settings(&home, &pane);
    let tap = part.head(&home, &pane).unwrap().tap.unwrap();
    part.tap(&tap, &home, &pane);
    back(&part);
    // Esc closes one thing after the other.
    let mut part = Usage {
        whole: true,
        ..settings(&home, &pane)
    };
    press(&mut part, &home, &pane, &[Code::Esc]);
    assert!(part.open() && listed(&part, &home).is_empty());
    press(&mut part, &home, &pane, &[Code::Esc]);
    assert!(!part.open());
}

// [settings.now]
#[test]
fn turning_summaries_back_on_names_every_reader_even_before_the_feed_catches_up() {
    let (mut home, pane) = (busy(), cx(48));
    let switch = Setting::SummarizeSessions;
    let row = home
        .settings
        .rows
        .iter_mut()
        .find(|row| row.setting == switch)
        .unwrap();
    row.note = Some("Session text goes to Claude, at most 20 cents a day.".into());
    let mut part = settings(&home, &pane);
    let tap = Tap(switch.name().into());
    let off = asks(part.tap(&tap, &home, &pane));
    assert_eq!(off, set(switch, false));
    part.reply_to(&off, HomeReply::Done, &home, &pane);
    let lines = part.lines(&home, &pane);
    assert_eq!(selected_setting(&part, &home), "> [ ] Summarize sessions");
    let notice = lines
        .iter()
        .filter(|line| line.asks)
        .map(|line| line.text())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        notice.contains("Codex, or Antigravity. Max $0.20/day."),
        "{notice}"
    );
    let on = asks(press(&mut part, &home, &pane, &[Code::Enter]));
    assert_eq!(on, set(Setting::SummarizeIncludingGrok, true));
    part.reply_to(&on, HomeReply::Done, &home, &pane);
    assert_eq!(selected_setting(&part, &home), "> [✓] Summarize sessions");
    assert!(text(&part.lines(&home, &pane)).contains("Antigravity"));
    assert_eq!(asks(part.tap(&tap, &home, &pane)), off);
}

#[test]
fn a_change_is_sent_at_once_and_shows_when_the_daemon_has_it() {
    let (mut home, pane) = (busy(), cx(48));
    let mut part = settings(&home, &pane);
    let row = |part: &Usage, home: &Home, at: usize| listed(part, home).swap_remove(at);
    // Enter, Space, and a tap do the same.
    let off = set(Setting::ClaimResets, false);
    let claim = [Code::Down, Code::Down, Code::Enter];
    assert_eq!(asks(press(&mut part, &home, &pane, &claim)), off);
    assert_eq!(row(&part, &home, 2), "> [✓] Claim usage resets");
    // The same again has nothing to add while the daemon works.
    assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
    assert_eq!(
        part.reply_to(&off, HomeReply::Done, &home, &pane),
        Did::Done
    );
    // Its next state comes a moment later. The row doesn't jump back until then.
    assert_eq!(row(&part, &home, 2), "> [ ] Claim usage resets");
    let on = set(Setting::ClaimResets, true);
    assert_eq!(asks(press(&mut part, &home, &pane, &[Code::Char(' ')])), on);
    part.reply_to(&on, HomeReply::Done, &home, &pane);
    assert_eq!(row(&part, &home, 2), "> [✓] Claim usage resets");
    let tap = Tap(Setting::RenewSignIns.name().into());
    let did = part.tap(&tap, &home, &pane);
    assert_eq!(asks(did), set(Setting::RenewSignIns, false));
    assert_eq!(selected_setting(&part, &home), "> [✓] Renew sign-ins");

    // What the daemon says goes before what it said earlier.
    home.settings.rows[0].on = false;
    part.changed(&home, &pane);
    assert_eq!(row(&part, &home, 2), "[ ] Claim usage resets");

    // There is nothing to the sides of a row.
    for code in [Code::Left, Code::Right] {
        let did = press(&mut settings(&home, &pane), &home, &pane, &[code]);
        assert_eq!(did, Did::Done, "{code:?}");
    }
}

// [settings.now]
#[test]
fn a_refused_change_says_why_and_the_row_stays_as_it_is() {
    let (mut home, pane) = (busy(), cx(48));
    let mut part = settings(&home, &pane);
    let claim = [Code::Down, Code::Down, Code::Enter];
    let off = asks(press(&mut part, &home, &pane, &claim));
    let say = "The daemon isn't running.".to_owned();
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: say.clone(),
    };
    let did = part.reply_to(&off, refused, &home, &pane);
    assert_eq!(did, Did::And(Then::Say(say)));
    assert_eq!(listed(&part, &home)[2], "> [✓] Claim usage resets");
    assert_eq!(asks(press(&mut part, &home, &pane, &[Code::Enter])), off);

    // The daemon would refuse this one, and its row says why.
    let row = &mut home.settings.rows[0];
    (row.on, row.fixed) = (false, Some("The service turns this off.".into()));
    let mut part = settings(&home, &pane);
    for code in [Code::Down, Code::Down, Code::Enter, Code::Char(' ')] {
        assert_eq!(press(&mut part, &home, &pane, &[code]), Did::Done);
    }
    let tap = Tap(Setting::ClaimResets.name().into());
    assert_eq!(part.tap(&tap, &home, &pane), Did::Done);
    let shown = text(&part.lines(&home, &pane));
    let row = "\n>[ ] Claim usage resets\n     The service turns this off.\n";
    assert!(shown.contains(row), "{shown}");
}

#[test]
fn the_highlight_stays_in_the_settings_and_with_its_item() {
    let (mut home, pane) = (busy(), cx(48));
    let mut part = settings(&home, &pane);
    let at = |part: &Usage, home: &Home| {
        let rows = listed(part, home).into_iter();
        let marked: Vec<_> = rows.filter(|row| row.starts_with('>')).collect();
        assert_eq!(marked.len(), 1);
        marked.concat()
    };
    let (first, last) = ("> N   New sessions", "> [✓] Renew sign-ins");
    // An arrow too many doesn't leave them.
    assert_eq!(press(&mut part, &home, &pane, &[Code::Up]), Did::Done);
    assert_eq!(at(&part, &home), first);
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down; 16]), Did::Done);
    assert_eq!(at(&part, &home), last);
    press(&mut part, &home, &pane, &[Code::Home]);
    assert_eq!(at(&part, &home), first);
    press(&mut part, &home, &pane, &[Code::End, Code::Up, Code::Up]);
    assert_eq!(at(&part, &home), "> [✓] Summarize sessions");
    // Letters are for the prompt.
    let letter = press(&mut part, &home, &pane, &[Code::Char('x')]);
    assert_eq!(letter, Did::Pass);

    // The daemon changes its rows while they are open.
    home.settings.quality = None;
    home.settings.rows.remove(0);
    part.changed(&home, &pane);
    assert_eq!(at(&part, &home), "> [✓] Summarize sessions");
    let rows = &mut home.settings.rows;
    rows.retain(|row| row.setting != Setting::SummarizeSessions);
    part.changed(&home, &pane);
    assert_eq!(at(&part, &home), first);
    press(&mut part, &home, &pane, &[Code::Down, Code::Down]);
    assert_eq!(
        asks(press(&mut part, &home, &pane, &[Code::Enter])),
        set(Setting::ApprovePermissions, false)
    );
}

#[test]
fn the_settings_close_only_when_there_is_nothing_to_set() {
    let (home, pane) = (busy(), cx(48));
    // A sign-in that opened a while ago is no reason to close them.
    let mut part = Usage::default();
    part.enter(From::Below, &home, &pane);
    let add = asks(press(&mut part, &home, &pane, &[Code::Enter; 2]));
    press(
        &mut part,
        &home,
        &pane,
        &[Code::Left, Code::Right, Code::Enter],
    );
    let shown = listed(&part, &home);
    assert_eq!(shown.len(), Setting::ALL.len() + Quality::ALL.len());
    part.reply_to(&add, HomeReply::Done, &home, &pane);
    assert_eq!(listed(&part, &home), shown);

    for gone in [
        // The last login went away.
        crate::sample::first_run(),
        // An earlier daemon answers after a step back.
        Home {
            settings: Settings::default(),
            ..home.clone()
        },
    ] {
        let mut part = settings(&home, &pane);
        part.changed(&gone, &pane);
        assert!(!part.open());
        assert!(listed(&part, &gone).is_empty());
    }
}

#[test]
fn settings_have_space_between_them_for_a_thumb_or_where_there_is_room() {
    let home = busy();
    let rows = |cx: &Cx| {
        // The last row has to be in view to open them.
        let part = settings(&home, &tall(cx.width, 60));
        let lines = part.lines(&home, cx);
        let blank = lines.iter().filter(|line| is_blank(line)).count();
        (lines.len(), blank)
    };
    // One after the shortcuts, one under the words above the switches, and one between them.
    let (all, close, short) = ((54, 16), (39, 1), (29, 1));
    let alone = |rows, width| Cx {
        rows,
        room: None,
        ..cx(width)
    };
    let low = |rows| alone(rows, 48);
    for (pane, shown) in [
        (low(60), all),
        (low(54), all),
        (low(53), close),
        (low(39), close),
        (low(38), short),
        // Beside other parts, all of the sentences show. The others give way first.
        (tall(48, 54), all),
        (tall(48, 53), close),
        (tall(48, 5), close),
    ] {
        assert_eq!(rows(&pane), shown, "{pane:?}");
    }
    // On a phone, each shortcut has space above it, too.
    assert_eq!(rows(&alone(20, 37)).1, 18);
}

#[test]
fn local_models_shortcut_and_tap_open_setup_and_fit_all_widths() {
    let home = busy();
    let expected = Did::And(Then::Tap(Which::Setup, Tap(settings::LOCAL_MODELS.into())));
    for key in [Code::Char('l'), Code::Char('L')] {
        let pane = cx(50);
        let mut part = settings(&home, &pane);
        assert_eq!(press(&mut part, &home, &pane, &[key]), expected);
        assert!(!part.open());
    }
    {
        let pane = cx(50);
        let mut part = settings(&home, &pane);
        let tap = Tap(settings::LOCAL_MODELS.into());
        assert_eq!(part.tap(&tap, &home, &pane), expected);
        assert!(!part.open());
    }
    for width in [27, 30, 37, 40, 50, 54, 76, 80, 120] {
        let pane = Cx {
            room: None,
            ..cx(width)
        };
        let mut part = Usage::default();
        part.tap(&Tap(crate::controls::SETTINGS.into()), &home, &pane);
        assert!(part.open());
        let rows = part.lines(&home, &pane);
        let top = rows.iter().find(|row| row.key == settings::REVIEW).unwrap();
        assert!(rows.iter().any(|row| row.key == defaults::OPEN));
        let cells: usize = top.left.iter().map(Piece::width).sum();
        assert!(cells <= usize::from(width), "{width}: {}", top.text());
        if width < 34 {
            assert_eq!(top.text(), "R Setup   L Local");
        } else {
            assert_eq!(top.text(), "R  Review setup   L  Local models");
        }
        let taps: Vec<_> = top
            .left
            .iter()
            .filter_map(|piece| match piece {
                Piece::Text { tap, .. } => tap.as_ref().map(|t| t.0.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(taps, [settings::REVIEW, settings::LOCAL_MODELS]);
    }
}

#[test]
fn the_highlight_goes_through_the_logins_and_stays_with_its_own() {
    let (mut part, mut home, pane) = (Usage::default(), busy(), cx(76));
    part.enter(From::Above, &home, &pane);
    let at = |part: &Usage, home: &Home| {
        let lines = part.lines(home, &pane).into_iter();
        let marked: Vec<_> = lines
            .filter(|line| line.marked)
            .map(|line| line.key)
            .collect();
        marked.join(" ")
    };
    assert_eq!(at(&part, &home), "codex-a");
    assert_eq!(press(&mut part, &home, &pane, &[Code::Up]), Did::Pass);
    press(&mut part, &home, &pane, &[Code::Down; 4]);
    assert_eq!(at(&part, &home), "claude-b");
    // Another order moves the row, and the highlight with it. A removed login leaves its place.
    home.usage.logins.swap(0, 4);
    part.changed(&home, &pane);
    assert_eq!(at(&part, &home), "claude-b");
    home.usage.logins.remove(0);
    part.changed(&home, &pane);
    assert_eq!(at(&part, &home), "codex-b");
    // Another row closes what the last one showed. A low pane goes on with the whole list.
    let room = Some(4);
    let low = Cx { room, ..pane };
    press(&mut part, &home, &low, &[Code::Enter, Code::Down]);
    assert!(pills(&part, &home, &low).is_empty() && part.open());
    press(&mut part, &home, &low, &[Code::Esc]);
    assert!(!part.open());
    assert_eq!(press(&mut part, &home, &low, &[Code::Esc]), Did::Pass);
    press(&mut part, &home, &pane, &[Code::Down; 6]);
    assert_eq!(at(&part, &home), "last");
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down]), Did::Pass);
    // Letters belong to the prompt, and in a wide pane Right leads to the sessions.
    assert_eq!(
        press(&mut part, &home, &pane, &[Code::Char('h')]),
        Did::Pass
    );
    press(&mut part, &home, &pane, &[Code::Up]);
    assert_eq!(
        press(&mut part, &home, &tall(48, 40), &[Code::Right]),
        Did::Pass
    );
}

#[test]
fn a_second_tap_folds_a_login_and_a_tap_on_a_pill_does_what_it_says() {
    let (mut part, home) = (Usage::default(), busy());
    let pane = tall(48, 60);
    let tap = |part: &mut Usage, tap: &str| part.tap(&Tap(tap.into()), &home, &pane);
    assert_eq!(tap(&mut part, "login claude-b"), Did::Done);
    assert_eq!(pills(&part, &home, &pane).len(), 4);
    assert_eq!(pills(&part, &home, &pane)[0], ">Read again");
    assert_eq!(act(tap(&mut part, "pill 0 claude-b")), LoginAct::ReadAgain);
    tap(&mut part, "login claude-b");
    assert!(pills(&part, &home, &pane).is_empty());
    let add = tap(&mut part, "pill 0 ");
    assert_eq!((add, &part.step), (Did::Done, &Some(Step::Add)));
    let limit = tap(&mut part, "pill 9 ");
    assert_eq!(limit, Did::Done, "a pill that is gone");
    let Did::And(Then::Ask(open)) = tap(&mut part, "open s0") else {
        panic!("a session opens");
    };
    let session = "s0".into();
    assert_eq!(
        open,
        HomeRequest::Open {
            session,
            from: None,
            need: None,
        }
    );
}

#[test]
fn names_are_short_as_long_as_they_differ() {
    let login = |id: &str, client, name: &str| Login {
        id: id.into(),
        client,
        name: name.into(),
        ..busy().usage.logins.remove(0)
    };
    let (claude, codex) = (Client::Claude, Client::Codex);
    let logins = [
        login("a", claude, "ann@example.com"),
        login("b", claude, "bo@example.com"),
        login("c", claude, "bo@example.org"),
        login("d", codex, "ann@example.com"),
        login("e", codex, "codex:work"),
        login("f", codex, "Codex 2"),
        login("g", codex, "@home"),
    ];
    let names: Vec<_> = logins.iter().map(|login| name(login, &logins)).collect();
    assert_eq!(
        names,
        [
            "Claude ann",
            "Claude bo@example.com",
            "Claude bo@example.org",
            "Codex ann",
            "Codex work",
            "Codex 2",
            "Codex @home",
        ]
    );
}

fn preview_head(part: &Usage, key: &str, home: &Home) -> String {
    let head = part.preview_head(key, home, &cx(76));
    let rows = head.map(|head| head.rows(76, false, false));
    rows.unwrap_or_default().iter().map(Line::text).collect()
}

#[test]
fn the_preview_shows_both_limits_with_their_curves_and_the_sessions() {
    let mut home = busy();
    home.sessions.truncate(3);
    let part = Usage::default();
    let beside = |width, rows| Cx {
        rows,
        focused: false,
        ..cx(width)
    };
    let lines = part.preview("claude-b", &home, &beside(77, 60));
    let shown = text(&lines);
    let rows: Vec<_> = shown.lines().map(str::trim_end).collect();
    assert_eq!(
        preview_head(&part, "claude-b", &home),
        "◔ Claude B  Claude Max 20x"
    );
    assert_eq!(
        rows[..5],
        [
            " 5 agents · 3%/h over 3h · 2%/h over 2 days",
            " 43% left, resets Mon 1pm. Empty in ~24h.",
            "",
            " Week  43%",
            " [~43%]",
        ]
    );
    // Nine rows of the week with its days, and six of the last day with its hours.
    assert!(
        rows[13].contains("Sun") && rows[13].contains("Fri"),
        "{shown}"
    );
    assert_eq!(rows[14..18], ["", "", " 5 hours  62%", " [~62%]"]);
    assert!(rows[23].contains("9pm"), "{shown}");
    assert_eq!(
        rows[24..],
        [
            "",
            "",
            " Fable week  empty, resets Mon 1pm",
            " Free reset  1 until 3 Jan. Vapor claims it when this login is empty.",
            " Read        2m ago",
            " Sign-in     expires Tue 3pm",
            " Signed in   2d ago, by you",
            "",
            " ● Fix the flaky upload test  Opus high   2m",
            " ? Add rate limits to the public API  Opus high   3m",
        ]
    );
    assert!(lines.iter().all(|line| line.key == "claude-b"));
    // A low pane has lower curves, and a login without a history has none.
    let low = part.preview("claude-b", &home, &beside(48, 30));
    assert_eq!((curves(&lines), curves(&low)), (15, 8));
    home.usage.logins[4].week = None;
    home.usage.logins[4].day = None;
    let none = part.preview("claude-b", &home, &beside(77, 60));
    assert_eq!(curves(&none), 0);
    assert!(text(&none).contains("5 hours     62% left, resets 5pm"));
    assert_eq!(part.preview("last", &home, &beside(77, 60)), []);
    assert_eq!(preview_head(&part, "last", &home), "");
}

fn states() -> impl Strategy<Value = LoginState> {
    let hold = (proptest::option::of(0..9 * HOUR), "[a-z ]{0,60}");
    prop_oneof![
        4 => Just(LoginState::Ready),
        1 => Just(LoginState::Kept),
        2 => Just(LoginState::Empty),
        1 => Just(LoginState::SignedOut),
        1 => Just(LoginState::Parked),
        1 => Just(LoginState::Unknown),
        1 => hold.prop_map(|(until, reason)| LoginState::OnHold {
            until: until.map(|soon| NOW + soon),
            reason,
        }),
    ]
}

/// The logins of the busy day, each in some state that nobody planned for.
fn days() -> impl Strategy<Value = Home> {
    let login = (
        states(),
        (0_u8..=100, 0_u8..=100, 0..9 * WEEK),
        proptest::option::of(0_u32..2_000),
        (0_u32..3, any::<bool>(), proptest::option::of(0..WEEK)),
        "[a-z@: 鍵]{0,40}",
        proptest::option::of("[a-z ]{0,60}"),
        (0..2 * WEEK, any::<bool>()),
        (0_u8..4, any::<bool>(), any::<bool>(), 0..2 * DAY),
    );
    let logins = proptest::collection::vec(login, 1..9);
    (logins, any::<bool>()).prop_map(|(logins, known)| {
        let mut home = busy();
        home.usage.logins.truncate(logins.len());
        home.usage.curve = home.usage.curve.filter(|_| known);
        for (login, new) in home.usage.logins.iter_mut().zip(logins) {
            let (state, (week, five, resets), speed, claims, name, trouble, (age, curves), files) =
                new;
            login.state = state;
            login.windows[0].left = week;
            login.windows[0].resets = Some(NOW + resets);
            login.windows[1].left = five;
            login.speed = speed;
            (login.to_claim, login.claims_itself) = (claims.0, claims.1);
            login.claim_by = claims.2.map(|soon| NOW + soon);
            login.name = name;
            login.trouble = trouble;
            login.read = Some(NOW - age);
            login.week = login.week.take().filter(|_| curves);
            let (files, is_first, waits, added) = files;
            let all = [Files::Shared, Files::Own, Files::Separate];
            login.uses = all.get(usize::from(files)).map(|files| Uses {
                files: *files,
                first: (!is_first).then(|| "claude-a".into()),
                waits,
            });
            login.changed = waits.then_some(Change {
                what: Changed::Added,
                by: None,
                at: NOW - added,
            });
        }
        home
    })
}

fn codes() -> impl Strategy<Value = Code> {
    proptest::sample::select(vec![
        Code::Enter,
        Code::Enter,
        Code::Right,
        Code::Right,
        Code::Left,
        Code::Up,
        Code::Down,
        Code::Down,
        Code::Esc,
        Code::Home,
        Code::End,
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn every_row_fits_and_one_has_the_highlight(
        (home, next) in (days(), days()),
        codes in proptest::collection::vec(codes(), 0..12),
        width in 40_u16..=100,
        (room, tall) in (proptest::option::of(0_u16..80), any::<bool>()),
    ) {
        let pane = Cx { room, tall, ..cx(width) };
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        let check = |part: &Usage, home: &Home| {
            let lines = part.lines(home, &pane);
            // The screen cuts the title of a session.
            let title = |line: &&Line| line.tap.as_ref().is_some_and(|t| t.0.starts_with("open"));
            for line in lines.iter().filter(|line| !title(line)) {
                let cells = |pieces: &[Piece]| pieces.iter().map(Piece::width).sum::<usize>();
                let gap = if line.right.is_empty() { 0 } else { 2 };
                let used = usize::from(line.indent) + cells(&line.left) + gap + cells(&line.right);
                // The spaces around the first and the last pill hang over the edges.
                prop_assert!(used <= usize::from(width) + 2, "{used}: {}", line.text());
            }
            let marked = lines.iter().filter(|line| line.marked).count();
            let (rows, limit) = (lines.len(), part.limit(home, &pane));
            let most = limit.map_or(usize::MAX, |_| part.room(&pane));
            prop_assert!(rows <= most, "{rows} rows in {most}");
            // Without a row for it, the heading has the highlight.
            let none = limit.is_some_and(|limit| limit < 2);
            prop_assert!(marked == 1 || marked == 0 && none, "{marked} in {limit:?}");
            Ok(())
        };
        check(&part, &home)?;
        for code in codes {
            let did = part.key(Key::plain(code), &home, &pane);
            if let Did::And(Then::Ask(HomeRequest::Login { id, .. })) = did {
                prop_assert_eq!(Row::Login(id), part.at.clone());
            }
            check(&part, &home)?;
        }
        // The daemon sends other logins while someone looks at one.
        part.changed(&next, &pane);
        check(&part, &next)?;
        for login in &next.usage.logins {
            let lines = part.preview(&login.id, &next, &pane);
            prop_assert!(lines.iter().all(|line| line.key == login.id));
        }
    }
}

// [sessions.options]
#[test]
fn hidden_logins_and_their_session_models_use_the_client_mark() {
    let home = busy();
    let cx = Cx {
        pictures: true,
        ..cx(80)
    };
    let login = home
        .usage
        .logins
        .iter()
        .find(|l| l.id == "claude-b")
        .unwrap();
    let mark = Piece::Mark(crate::view::Mark::Client(login.client));
    let footer = fit::line(head::hidden(vec![login], &cx), Vec::new(), cx.width);
    assert!(footer.left.contains(&mark));
    assert!(footer.text().contains(&crate::ends::code(login)));
    let rows = sessions(login, &home, cx.width, &cx);
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|row| row.right.contains(&mark)));
}

// [usage.login]
#[test]
fn a_bar_has_a_color_if_the_login_can_take_work_or_is_empty() {
    let mut home = busy();
    let mut tone = |state: LoginState, left: u8| {
        let login = &mut home.usage.logins[0];
        (login.state, login.windows[0].left) = (state, left);
        let lines = Usage::default().lines(&home, &cx(48));
        let rows = lines.iter().flat_map(|line| &line.left);
        let mut bars = rows.filter_map(|piece| match piece {
            Piece::Bar { tone, .. } => Some(*tone),
            _ => None,
        });
        bars.next().unwrap()
    };
    assert_eq!(tone(LoginState::Ready, 62), Tone::Remaining(62));
    assert_eq!(tone(LoginState::Empty, 0), Tone::Remaining(0));
    // A full bar in green would say that work can go there.
    let held = LoginState::OnHold {
        until: None,
        reason: String::new(),
    };
    for state in [held, LoginState::SignedOut, LoginState::Parked] {
        assert_eq!(tone(state, 88), Tone::Dim);
    }
    // A mission's manager can still use this one.
    assert_eq!(tone(LoginState::Kept, 88), Tone::Remaining(88));
}

/// The login is empty until then.
fn returns_in(login: &mut Login, seconds: Secs) {
    login.state = LoginState::Empty;
    (login.windows[0].left, login.windows[0].resets) = (0, Some(NOW + seconds));
}

// [usage.login]
#[test]
fn a_few_words_say_what_comes_next_for_a_login() {
    let ahead = |step, ahead: Vec<u16>| {
        Some(Curve {
            refills: Vec::new(),
            read: NOW,
            step,
            past: vec![430],
            ahead,
        })
    };
    type Case = (Option<Curve>, fn(&mut Login), &'static str, &'static str);
    let none = |_: &mut Login| {};
    let slow = ahead(HOUR, vec![429, 428, 427]);
    let cases: [Case; 20] = [
        (ahead(44 * 60, vec![0]), none, "empty in 44m", "empty 44m"),
        // The short words say which of the two it is, and on which day.
        (
            slow.clone(),
            |login| returns_in(login, 44 * 60),
            "ready in 44m",
            "ready 44m",
        ),
        (
            slow.clone(),
            |login| returns_in(login, 250 * 60),
            "ready 7:30pm",
            "ready 8pm",
        ),
        (
            slow.clone(),
            |login| returns_in(login, 500 * 60),
            "ready 11:40pm",
            "ready 12a",
        ),
        (
            slow.clone(),
            |login| returns_in(login, 615 * 60),
            "ready Fri 1:35a",
            "ready Fri",
        ),
        (
            slow.clone(),
            |login| returns_in(login, 1_160 * 60),
            "ready Fr 10:40a",
            "ready Fri",
        ),
        (
            slow.clone(),
            |login| returns_in(login, 2 * DAY + 500 * 60),
            "ready Sun 12am",
            "ready Sun",
        ),
        // A date says enough in a few cells.
        (
            slow.clone(),
            |login| returns_in(login, 9 * DAY),
            "ready 2 Jan",
            "2 Jan",
        ),
        (ahead(HOUR, vec![200, 0]), none, "empty ~5pm", "empty 5p"),
        (
            ahead(HOUR, vec![420, 410, 400]),
            none,
            "empty ~Sat 10am",
            "empty Sat",
        ),
        (slow.clone(), none, "resets Mon", "reset Mon"),
        // A scheduled reset keeps its day even in the last half hour.
        (
            slow.clone(),
            |login| login.windows[0].resets = Some(NOW + DAY + 500 * 60),
            "resets Fri",
            "reset Fri",
        ),
        (
            slow.clone(),
            |login| login.windows[0].resets = Some(NOW + 500 * 60),
            "resets 11:40pm",
            "reset 12a",
        ),
        // A working agent uses it, and so does work that Vapor has no agent count for.
        (
            slow.clone(),
            |login| login.speed = Some(0),
            "resets Mon",
            "reset Mon",
        ),
        (
            slow.clone(),
            |login| login.agents = Some(0),
            "resets Mon",
            "reset Mon",
        ),
        // The last reading can be at zero before the client reports the limit.
        (
            slow.clone(),
            |login| login.windows[0].left = 0,
            "ready Mon 1pm",
            "ready Mon",
        ),
        (
            slow.clone(),
            |login| (login.windows[0].left, login.windows[0].resets) = (0, None),
            "empty",
            "empty",
        ),
        // Nothing uses it, and nothing stops it.
        (
            slow.clone(),
            |login| (login.agents, login.speed) = (Some(0), Some(0)),
            "",
            "",
        ),
        (
            ahead(HOUR, vec![200, 0]),
            |login| (login.agents, login.speed) = (Some(0), Some(0)),
            "",
            "",
        ),
        (
            slow,
            |login| login.state = LoginState::Kept,
            "for missions",
            "missions",
        ),
    ];
    for (week, change, long, short) in cases {
        let mut home = one(change);
        home.usage.logins[0].week = week;
        // A phone has the short words.
        for (width, words) in [(48, long), (37, short)] {
            let row = text(&Usage::default().lines(&home, &tall(width, 4))[1..2]);
            let after = row.split_once("%]").unwrap().1.trim_start();
            match words {
                "" => assert!(after.starts_with('0'), "{width}: {row}"),
                words => assert!(after.starts_with(&format!("{words} ")), "{width}: {row}"),
            }
        }
    }
    // The next one gets the work that has nowhere else to go.
    let home = crate::sample::eleven();
    let shown = text(&Usage::default().lines(&home, &tall(48, 24)));
    let next: Vec<_> = shown
        .lines()
        .filter(|row| row.contains("next up"))
        .collect();
    assert_eq!(next.len(), 2, "{shown}");
    assert!(next[0].contains("lee [100%]") && next[1].contains("joe [71%]"));
}

// [usage.login] The icon and the three letters take six cells, and the bar has the rest.
#[test]
fn an_icon_takes_two_cells_and_the_name_of_a_client_three() {
    let home = busy();
    let before = |pictures| {
        let pane = Cx { pictures, ..cx(48) };
        let lines = Usage::default().lines(&home, &pane);
        let row = |id| lines.iter().find(|line| line.key == id).unwrap();
        // The first login of a client has the icon, and the others keep its place free.
        ["codex-a", "codex-b"].map(|id| {
            let pieces = row(id).left.iter();
            let pieces = pieces.take_while(|piece| !matches!(piece, Piece::Bar { .. }));
            pieces.map(Piece::width).sum::<usize>()
        })
    };
    assert_eq!(before(true), [7, 7], "2 and 3, with a space after each");
    assert_eq!(before(false), [8, 8]);
}

// [usage.login] An icon leads each group, including a collapsed group. The
// same login codes and numbers work in a terminal that declines pictures.
#[test]
fn usage_groups_keep_their_marks_and_their_remaining_capacity() {
    use crate::view::Mark;
    let home = busy();
    for width in [40, 50, 60, 80] {
        let pane = Cx {
            pictures: true,
            ..tall(width, 24)
        };
        let lines = Usage::default().lines(&home, &pane);
        let marks: Vec<_> = lines
            .iter()
            .flat_map(|l| &l.left)
            .filter_map(|piece| match piece {
                Piece::Mark(Mark::Client(client)) => Some(*client),
                _ => None,
            })
            .collect();
        assert_eq!(marks, [Client::Codex, Client::Claude, Client::Antigravity]);
        for left in [39, 43, 59, 71] {
            let bar = lines
                .iter()
                .flat_map(|l| &l.left)
                .find_map(|piece| match piece {
                    Piece::Bar {
                        left: share, tone, ..
                    } if *share == left => Some(*tone),
                    _ => None,
                })
                .unwrap();
            let theme = crate::theme::Theme {
                colors: Some(crate::theme::Colors {
                    ink: crate::theme::Rgb([230; 3]),
                    paper: crate::theme::Rgb([20; 3]),
                }),
                ..Default::default()
            };
            assert_ne!(theme.look(bar), theme.look(Tone::Text), "{left}%");
        }
        let plain = Cx {
            pictures: false,
            ..pane
        };
        let fallback = text(&Usage::default().lines(&home, &plain));
        assert!(fallback.contains("coa") && fallback.contains("43%"));
    }
}

fn metered() -> Home {
    use vapor_proto::home::{TokenRate, Trend::*};
    let mut home = busy();
    home.usage.rates = Some([
        TokenRate {
            tokens: 84_200,
            trend: Some(Up),
        },
        TokenRate {
            tokens: 1_730_000,
            trend: Some(Down),
        },
        TokenRate {
            tokens: 12_000_000,
            trend: Some(Record),
        },
    ]);
    home
}

// [usage.line]
#[test]
fn compact_usage_shows_the_wait_beside_the_chart() {
    use crate::link::FromDaemon;
    use crate::paint::Canvas;
    use crate::screen::{Screen, parts};
    use crate::theme::Theme;
    use vapor_proto::home::HomeEvent;

    let mut screen = Screen::new(parts(), None, None);
    screen.clock(NOW, 0);
    screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(metered()))), 0);
    for (width, label) in [
        (40, "Left"),
        (60, "Total left"),
        (80, "Combined weekly quota left"),
    ] {
        screen.resize(width, 30);
        let shown = Canvas::new(screen.frame(), 30, &Theme::default())
            .grid
            .text();
        let (_, usage) = shown.split_once("USAGE").unwrap();
        for word in [
            label, "32%", "38%", "87%", "43%", "tok/hr", "tok/day", "tok/wk",
        ] {
            assert!(usage.contains(word), "{width}: missing {word} in {usage}");
        }
        assert!(!usage.contains("Login "), "{usage}");
        for word in ["Sessions may pause", "Sat 10pm–Sun 5am"] {
            assert_eq!(usage.contains(word), width == 80, "{width}: {usage}");
        }
    }
    let mut home = metered();
    home.usage.logins[0].state = LoginState::Empty;
    home.usage.outlook = Outlook::Empty {
        resets: Some(NOW + HOUR / 2),
        to_claim: 0,
    };
    let shown = text(&Usage::default().compact(&home, &Cx { rows: 3, ..cx(80) }));
    assert!(shown.contains("At limit, retry in 30m"), "{shown}");
}

// [usage.line]
#[test]
fn compact_usage_keeps_the_daily_total_as_rows_run_out() {
    let part = Usage::default();
    let mut home = metered();
    for width in [24, 26, 28, 29, 36, 40, 60, 80] {
        for rows in 1..=3 {
            let pane = Cx { rows, ..cx(width) };
            let lines = part.compact(&home, &pane);
            let shown = text(&lines);
            assert!(!lines.is_empty() && lines.len() <= usize::from(rows));
            // In a single row, the narrowest panes leave out a word, and never the curve.
            let brief = width < 29 && rows == 1;
            let total = if brief {
                "▼ 1.73M/day"
            } else {
                "▼ 1.73M tok/day"
            };
            assert!(shown.contains(total), "{width}x{rows} {shown}");
            assert!(shown.contains("43%"), "{shown}");
            // With more rows, those have the curve above the daily total.
            let high = match (width, rows) {
                (..30, 2..) => rows - 1,
                (_, rows) => rows.min(2),
            };
            assert_eq!(curves(&lines), usize::from(high), "{width}x{rows} {shown}");
            if rows == 3 && width >= 36 {
                for words in ["tok/hr", "tok/wk", "now"] {
                    assert!(shown.contains(words), "{shown}");
                }
            }
            if rows == 1 {
                assert!(
                    !shown.contains("tok/hr") && !shown.contains("tok/wk"),
                    "{shown}"
                );
            }
            for (n, line) in lines.iter().enumerate() {
                assert_eq!(line.marked, n == 0);
                assert_eq!(line.tap, Some(Tap("compact-usage".into())));
                let cells = line.left.iter().chain(&line.right).map(Piece::width);
                let gap = if line.left.is_empty() || line.right.is_empty() {
                    0
                } else {
                    2
                };
                assert!(cells.sum::<usize>() + gap <= usize::from(width), "{shown}");
            }
        }
    }
    let pane = Cx {
        rows: 1,
        focused: false,
        ..cx(24)
    };
    home.usage.rates.as_mut().unwrap()[1].tokens = u64::MAX;
    let lines = part.compact(&home, &pane);
    assert!(!lines[0].marked);
    assert!(text(&lines).contains("18.4E/day"));
    // Before there is a curve, a sentence says when it comes, where it has room.
    let mut home = crate::sample::too_soon();
    home.usage.rates = metered().usage.rates;
    for (width, rows, says) in [
        (24, 1, "Show usage"),
        (40, 1, "Show usage"),
        (65, 1, "Show usage"),
        (66, 1, "Chart and rates need 3h of readings · Show usage"),
        (24, 2, "Show usage"),
        (40, 2, "Show usage"),
        (53, 2, "Chart and rates need 3h of readings"),
        (24, 3, "Show usage"),
        (40, 3, "Chart and rates"),
        (53, 3, "Chart and rates need 3h of readings"),
    ] {
        let shown = text(&part.compact(&home, &Cx { rows, ..cx(width) }));
        let first = shown.trim_start_matches([' ', '>']);
        assert!(first.starts_with(says), "{width}x{rows} {shown}");
    }
    // The button leads to the logins and stays. The sentence joins it to its end or not at all.
    for rates in [home.usage.rates, None] {
        home.usage.rates = rates;
        for width in 1..=100 {
            for rows in 1..=3 {
                let lines = part.compact(&home, &Cx { rows, ..cx(width) });
                let shown = text(&lines);
                assert!(lines.len() <= usize::from(rows), "{width}x{rows} {shown}");
                // Beside the tokens of a day it needs a few cells more.
                let has_rates = rates.is_some() && width >= RATE_WIDTH;
                let least = if has_rates && rows == 1 { 24 } else { 10 };
                let has_button = shown.contains("Show usage");
                assert_eq!(has_button, width >= least, "{width}x{rows} {shown}");
                let says = ["Chart and rates", "readings"].map(|part| shown.contains(part));
                assert_eq!(says[0], says[1], "{width}x{rows} {shown}");
                assert_eq!(shown.contains("▼ 1.73M"), has_rates, "{shown}");
                for line in &lines {
                    let cells = line.left.iter().chain(&line.right).map(Piece::width);
                    assert!(
                        cells.sum::<usize>() <= width.into(),
                        "{width}x{rows} {shown}"
                    );
                }
            }
        }
    }
}

// [usage.line] [usage.actions]
#[test]
fn compact_usage_opens_all_logins_even_if_the_forecast_went_away() {
    let mut home = metered();
    let mut part = Usage::default();
    let pane = Cx { rows: 3, ..cx(50) };
    let full = Cx {
        room: None,
        rows: 36,
        ..pane
    };
    let lines = part.compact(&home, &pane);
    let tap = lines.last().unwrap().tap.as_ref().unwrap();
    assert_eq!(part.tap(tap, &home, &pane), Did::Done);
    assert!(part.open());
    let lines = part.lines(&home, &full);
    assert!(curves(&lines) >= 2 && text(&lines).contains("tok/wk"));
    assert!(
        lines
            .iter()
            .any(|l| l.marked && l.key == home.usage.logins[0].id)
    );
    assert_eq!(press(&mut part, &home, &full, &[Code::Enter]), Did::Done);
    assert!(!pills(&part, &home, &full).is_empty());
    assert_eq!(press(&mut part, &home, &full, &[Code::Esc]), Did::Done);
    assert!(part.open());
    home.usage.curve = None;
    part.changed(&home, &full);
    assert_eq!(press(&mut part, &home, &full, &[Code::Esc]), Did::Done);
    assert!(!part.open());
    let lines = part.compact(&home, &pane);
    assert!(text(&lines).contains("tok/day") && curves(&lines) == 0);
    home.usage.rates = None;
    let lines = part.compact(&home, &pane);
    assert!(!text(&lines).contains("tok/"));
    assert!(lines.iter().any(|line| !line.text().trim().is_empty()));
    assert_eq!(
        part.tap(lines[0].tap.as_ref().unwrap(), &home, &pane),
        Did::Done
    );
    assert!(part.open());
}

// [usage.line] Depletion and reset dates take priority. Each rate takes
// one row and stays beside the curve when a live update changes its width.
#[test]
fn rates_fit_below_the_forecast_without_displacing_a_login() {
    let before = Usage::default().lines(&busy(), &tall(48, 20));
    let mut home = metered();
    let lines = Usage::default().lines(&home, &tall(48, 20));
    let keys = |rows: &[Line]| rows.iter().map(|l| l.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&lines), keys(&before));
    let shown = text(&lines);
    for words in [
        "Sessions may pause",
        "Sat 10pm–Sun 5am",
        "84.2k",
        "tok/hr",
        "tok/day",
        "tok/wk",
        "▲",
        "▼",
        "★",
    ] {
        assert!(shown.contains(words), "{words} missing in {shown}");
    }
    assert_eq!(text(&lines[..2]), text(&before[..2]));
    for width in [40, 48, 60, 80, 92] {
        let pane = tall(width, 22);
        for rate in home.usage.rates.as_mut().unwrap() {
            rate.tokens = u64::MAX;
        }
        let rows = Usage::default().lines(&home, &pane);
        for line in &rows {
            let cells: usize = line.left.iter().chain(&line.right).map(Piece::width).sum();
            assert!(cells <= usize::from(width), "{width}: {line:?}");
        }
    }
}

// [usage.actions] [prompt.choice]
#[test]
fn a_connection_only_setup_can_add_a_subscription_or_cancel_without_signing_in() {
    let mut home = crate::sample::connections();
    home.settings = busy().settings;
    for width in [37, 56, 76] {
        let pane = cx(width);
        let mut part = Usage::default();
        part.enter(From::Above, &home, &pane);
        let shown = text(&part.lines(&home, &pane));
        assert!(
            shown.contains("Add a login") && shown.contains("Settings"),
            "{shown}"
        );
        assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
        assert!(text(&part.lines(&home, &pane)).contains("Codex"));
        assert_eq!(press(&mut part, &home, &pane, &[Code::Esc]), Did::Done);
        assert_eq!(text(&part.lines(&home, &pane)), shown);
        assert_eq!(
            asks(press(
                &mut part,
                &home,
                &pane,
                &[Code::Enter, Code::Right, Code::Enter]
            )),
            HomeRequest::AddLogin {
                client: Client::Codex
            }
        );
        let mut settings = settings(&home, &pane);
        settings.changed(&home, &pane);
        assert!(settings.open());
        assert!(text(&settings.lines(&home, &pane)).contains("connections"));
    }
}

// [usage.actions] [settings.first-run]
#[test]
fn a_team_policy_closes_login_settings_and_rejects_old_taps() {
    let mut home = busy();
    let pane = cx(76);
    let mut part = settings(&home, &pane);
    home.choices.connection_policy.connections_only = true;
    part.changed(&home, &pane);
    assert!(!part.open());
    assert!(part.lines(&home, &pane).is_empty());
    assert!(part.compact(&home, &pane).is_empty());
    assert_eq!(part.key(Key::plain(Code::Enter), &home, &pane), Did::Pass);
    for tap in [COMPACT, "pill 0 ", "login claude-b", "pill 1 claude-b"] {
        assert_eq!(part.tap(&Tap(tap.into()), &home, &pane), Did::Pass);
    }
    home.choices.connection_policy.connections_only = false;
    part.changed(&home, &pane);
    assert!(!part.open());
    assert!(!part.lines(&home, &pane).is_empty());
}

// [prompt.default] [screen.widths]
#[test]
fn new_sessions_lists_models_in_the_selected_subscription_order() {
    use vapor_proto::home::SubscriptionOrder;
    for preferred in vapor_proto::ProviderKind::ALL {
        let order = SubscriptionOrder::default().prefer(preferred);
        let mut home = crate::sample::quiet();
        home.choices.personal.order = Some(order);
        for width in [40, 80] {
            let pane = cx(width);
            let mut part = settings(&home, &pane);
            press(&mut part, &home, &pane, &[Code::Char('n')]);
            let shown = text(&part.lines(&home, &pane));
            let rows: Vec<_> = shown
                .lines()
                .filter(|l| l.contains("Automatic · "))
                .collect();
            assert_eq!(rows.len(), 3, "{shown}");
            for (row, client) in rows
                .iter()
                .zip(order.clients().into_iter().filter(|c| *c != Client::Grok))
            {
                assert!(row.contains(client.name()), "{order:?}\n{shown}");
            }
        }
    }
}

// [screen.select] [limit.other-client] A paste or cursor edit must replace the
// selected suggestion, and only the reviewed amount may reach the daemon.
#[test]
fn the_weekly_limit_accepts_a_paste_and_an_edit_before_review() {
    use vapor_proto::home::{DefaultEdit, PaidFallback};
    let mut home = busy();
    home.choices.paid_fallback = Some(PaidFallback {
        enabled: false,
        weekly: None,
        revision: [5; 32],
    });
    for width in [40, 120] {
        let pane = cx(width);
        let mut part = settings(&home, &pane);
        press(&mut part, &home, &pane, &[Code::Char('n')]);
        let tap = part
            .lines(&home, &pane)
            .into_iter()
            .find(|l| l.text().contains("Weekly limit"))
            .unwrap()
            .tap
            .unwrap();
        assert_eq!(part.tap(&tap, &home, &pane), Did::Done);
        assert_eq!(part.paste("$7.35", &home, &pane), Did::Done);
        assert_eq!(part.field().unwrap().text(), "$7.35");
        press(
            &mut part,
            &home,
            &pane,
            &[Code::Left, Code::Backspace, Code::Char('2')],
        );
        assert_eq!(part.field().unwrap().text(), "$7.25");
        assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);
        assert!(part.field().is_none());
        assert!(text(&part.lines(&home, &pane)).contains("$7.25?"));
        press(&mut part, &home, &pane, &[Code::Esc]);
        assert_eq!(part.field().unwrap().text(), "$7.25");
        press(&mut part, &home, &pane, &[Code::Enter]);
        assert!(matches!(
            asks(press(&mut part, &home, &pane, &[Code::Enter])),
            HomeRequest::ChangeDefault {edit:DefaultEdit::WeeklyAllowance {amount,..},..} if amount=="7.25"
        ));
        assert!(part.field().is_none());
    }
}

// [limit.other-client] [screen.widths] [screen.guard]
#[test]
fn paid_fallback_and_weekly_allowance_have_independent_reviews() {
    use vapor_proto::home::{DefaultEdit, PaidFallback};
    for width in [40, 60, 80, 120] {
        let pane = cx(width);
        let mut home = busy();
        let seen = PaidFallback {
            enabled: false,
            weekly: None,
            revision: [3; 32],
        };
        home.choices.paid_fallback = Some(seen.clone());
        let mut part = settings(&home, &pane);
        press(&mut part, &home, &pane, &[Code::Char('n')]);
        let click = |part: &mut Usage, label: &str| {
            let lines = part.lines(&home, &pane);
            let tap = lines
                .iter()
                .find(|l| l.text().contains(label) && l.tap.is_some())
                .and_then(|l| l.tap.as_ref())
                .unwrap_or_else(|| panic!("missing {label}\n{}", text(&lines)));
            part.tap(tap, &home, &pane)
        };
        assert_eq!(click(&mut part, "Paid fallback"), Did::Done);
        assert_eq!(click(&mut part, "On · Mistral"), Did::Done);
        let terms = text(&part.lines(&home, &pane));
        for word in ["$10", "OpenRouter", "automatically"] {
            assert!(terms.contains(word), "{terms}");
        }
        let mut changed = home.clone();
        changed.choices.paid_fallback.as_mut().unwrap().revision = [4; 32];
        assert!(matches!(
            press(&mut part, &changed, &pane, &[Code::Enter]),
            Did::And(Then::Say(_))
        ));
        assert_eq!(click(&mut part, "On · Mistral"), Did::Done);
        let request = asks(press(&mut part, &home, &pane, &[Code::Enter]));
        assert!(matches!(
            request,
            HomeRequest::ChangeDefault {
                edit: DefaultEdit::PaidFallback { enabled: true, .. },
                ..
            }
        ));
        assert_eq!(click(&mut part, "Weekly limit"), Did::Done);
        // Neither an empty edit nor a mistyped amount may review a different cap.
        for bad in ["0", "-5", "7..2", "2.121", "9999999999.991"] {
            let keys = bad.chars().map(Code::Char).collect::<Vec<_>>();
            press(&mut part, &home, &pane, &keys);
            assert!(
                matches!(
                    press(&mut part, &home, &pane, &[Code::Enter]),
                    Did::And(Then::Say(_))
                ),
                "{bad}"
            );
            press(&mut part, &home, &pane, &vec![Code::Backspace; keys.len()]);
            assert!(matches!(
                press(&mut part, &home, &pane, &[Code::Enter]),
                Did::And(Then::Say(_))
            ));
        }
        let keys: Vec<_> = "7.25"
            .chars()
            .map(Code::Char)
            .chain([Code::Enter])
            .collect();
        assert_eq!(press(&mut part, &home, &pane, &keys), Did::Done);
        assert!(text(&part.lines(&home, &pane)).contains("$7.25"));
        let request = asks(press(&mut part, &home, &pane, &[Code::Enter]));
        assert!(
            matches!(request,HomeRequest::ChangeDefault {edit:DefaultEdit::WeeklyAllowance {amount,seen:before},..} if amount=="7.25" && before==seen)
        );
    }
}

// [settings.now] [prompt.default] [screen.widths]
#[test]
fn home_and_each_subscription_have_independent_choices() {
    use vapor_proto::home::{DefaultEdit, Effort, Family};
    for width in [40, 60, 80] {
        let pane = cx(width);
        let mut home = busy();
        home.choices.personal.revision = "before".into();
        home.choices.personal.models = vec![Family::Sol, Family::Opus];
        home.choices.personal.efforts = vec![(Family::Opus, Effort::Low)];
        let mut part = settings(&home, &pane);
        let click = |part: &mut Usage, label: &str| {
            let lines = part.lines(&home, &pane);
            let tap = lines
                .iter()
                .find(|l| l.text().contains(label))
                .and_then(|l| l.tap.as_ref())
                .unwrap_or_else(|| panic!("missing {label}\n{}", text(&lines)));
            part.tap(tap, &home, &pane)
        };
        assert_eq!(click(&mut part, "New sessions"), Did::Done);
        let shown = text(&part.lines(&home, &pane));
        let home_row = shown
            .lines()
            .find(|l| l.contains("Home starts with"))
            .unwrap();
        assert!(
            home_row.contains("Claude") && shown.contains("Antigravity"),
            "{shown}"
        );
        for word in [
            "Home starts with",
            "Claude Code",
            "Opus",
            "Sol",
            "Default effort",
        ] {
            assert!(shown.contains(word), "{word}\n{shown}");
        }
        let change = |edit| HomeRequest::ChangeDefault {
            revision: "before".into(),
            edit,
        };
        click(&mut part, "Home starts with");
        assert_eq!(
            asks(click(&mut part, "Codex → Claude → Antigravity")),
            change(DefaultEdit::Order {
                order: Default::default()
            })
        );
        click(&mut part, "Claude Code");
        assert_eq!(
            asks(click(&mut part, "Sonnet")),
            change(DefaultEdit::Model {
                client: Client::Claude,
                model: Some(Family::Sonnet),
                effort: None,
                ultra: false,
                previous: None
            })
        );
        click(&mut part, "Sol");
        let automatic = asks(click(&mut part, "Automatic"));
        assert_eq!(
            automatic,
            change(DefaultEdit::Model {
                client: Client::Codex,
                model: None,
                effort: None,
                ultra: false,
                previous: None
            })
        );
        // This person is in New sessions. F4 would tell them to reopen it.
        let Did::And(Then::Say(message)) = part.reply_to(&automatic, HomeReply::Done, &home, &pane)
        else {
            panic!("missing confirmation");
        };
        assert!(
            message.contains("Home starts with Claude")
                && message.contains("select “Home starts with”")
                && !message.contains("F4"),
            "{message}"
        );
        click(&mut part, "Default effort");
        assert_eq!(
            asks(click(&mut part, "Balanced")),
            change(DefaultEdit::Effort {
                quality: Quality::Balanced
            })
        );
        assert_eq!(
            asks(click(&mut part, "Reset Opus")),
            change(DefaultEdit::ResetEffort {
                family: Family::Opus
            })
        );
    }
}

// [settings.now] [prompt.default] [screen.tap]
#[test]
fn a_single_connection_skips_the_home_and_effort_selectors_and_checks_the_revision() {
    let mut home = crate::sample::connections();
    home.settings = busy().settings;
    home.choices.connections.truncate(1);
    let pane = cx(40);
    let mut part = settings(&home, &pane);
    press(&mut part, &home, &pane, &[Code::Char('n')]);
    let shown = text(&part.lines(&home, &pane));
    assert!(shown.contains("Codex"), "{shown}");
    for word in ["Home starts", "effort", "Subscription", "Opus"] {
        assert!(!shown.contains(word), "{word}\n{shown}");
    }
    press(&mut part, &home, &pane, &[Code::Enter, Code::Enter]);
    let shown = text(&part.lines(&home, &pane));
    for word in ["Payments", "code-eu", "Cancel"] {
        assert!(shown.contains(word), "{word}\n{shown}");
    }
    home.choices.connections[0].revision = "new".into();
    part.changed(&home, &pane);
    let old = press(&mut part, &home, &pane, &[Code::Enter]);
    assert!(!matches!(old, Did::And(Then::Ask(_))), "{old:?}");
}

// [settings.now] [prompt.default]
#[test]
fn the_subscription_hint_never_promises_a_substitute_for_a_saved_model() {
    use vapor_proto::connection::ConnectionDefault;
    use vapor_proto::home::{Family, Room};
    let mut home = busy();
    home.choices.connections = crate::sample::connections().choices.connections;
    let c = &home.choices.connections[0];
    home.choices.connection_policy.defaults.insert(
        c.source.provider(),
        ConnectionDefault {
            id: c.id.clone(),
            revision: c.revision.clone(),
            stale: false,
            admin: false,
        },
    );
    home.choices.personal.models = vec![Family::Sol];
    home.choices.models = vec![Family::Sol];
    let pane = cx(80);
    let mut part = settings(&home, &pane);
    press(&mut part, &home, &pane, &[Code::Char('n')]);
    let key = part
        .lines(&home, &pane)
        .into_iter()
        .find(|row| row.text().trim_start().starts_with("Codex"))
        .unwrap()
        .tap
        .unwrap();
    part.tap(&key, &home, &pane);
    for status in [Some(Room::Ready), Some(Room::NoLogin), None] {
        let row = home
            .models
            .iter_mut()
            .find(|r| r.client == Client::Codex)
            .unwrap();
        if let Some(room) = status {
            row.models
                .iter_mut()
                .find(|m| m.family == Family::Sol)
                .unwrap()
                .room = room;
        } else {
            row.models.retain(|m| m.family != Family::Sol);
        }
        part.changed(&home, &pane);
        let shown = text(&part.lines(&home, &pane));
        if status == Some(Room::Ready) {
            assert!(
                shown.contains("--subscription") && shown.contains("with Sol"),
                "{shown}"
            );
        } else {
            assert!(
                shown.contains("Sol unavailable") && !shown.contains("--subscription"),
                "{shown}"
            );
        }
    }
}

// [usage.actions] Compare the actual ABI with the compiler-free terminal,
// including contradictory reports from a login that is changing state.
#[cfg(feature = "desktop")]
#[test]
fn every_login_menu_keeps_its_first_action_and_review_steps() {
    use vapor_proto::home::AntigravityLogin;
    let mut login = busy().usage.logins.remove(0);
    for state in [
        LoginState::Ready,
        LoginState::Empty,
        LoginState::SignedOut,
        LoginState::OnHold {
            until: None,
            reason: "test".into(),
        },
        LoginState::Parked,
        LoginState::Kept,
        LoginState::Unknown,
    ] {
        login.state = state;
        for slot in [
            None,
            Some(None),
            Some(Some(ExclusiveSlotState::Active)),
            Some(Some(ExclusiveSlotState::Parked)),
            Some(Some(ExclusiveSlotState::Switching)),
        ] {
            for files in [
                None,
                Some(Files::Own),
                Some(Files::Shared),
                Some(Files::Separate),
            ] {
                for flags in 0_u8..128 {
                    login.antigravity = slot.map(|slot| AntigravityLogin {
                        slot,
                        default: flags & 1 == 0,
                    });
                    login.trouble = (flags & 2 != 0).then(|| "read failed".into());
                    login.to_claim = u32::from(flags & 4 != 0);
                    login.by_name = flags & 8 != 0;
                    login.read = Some(if flags & 16 != 0 { 0 } else { NOW });
                    login.sign_in_expires = (flags & 32 != 0).then_some(NOW);
                    login.uses = files.map(|files| Uses {
                        files,
                        first: (flags & 64 != 0).then(|| "first".into()),
                        waits: false,
                    });
                    assert_eq!(
                        projected_menu(&login, NOW).unwrap(),
                        source_menu(&login, NOW)
                    );
                }
            }
        }
    }
}
