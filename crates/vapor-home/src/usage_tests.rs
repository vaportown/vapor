// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sample::{NOW, busy};
use proptest::prelude::*;
use vapor_proto::home::Uses;
use vapor_proto::settings::{Quality, Setting};

/// A pane with no rows to spare.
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

/// A pane with this many rows for the logins, beside a preview.
fn tall(width: u16, room: u16) -> Cx {
    Cx {
        room: Some(room),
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

// [usage.login]
#[test]
fn every_login_says_what_is_left_and_its_speed_or_why_nothing_can_use_it() {
    let (mut part, home) = (Usage::default(), busy());
    part.enter(From::Above, &home, &cx(48));
    assert_eq!(
        text(&part.lines(&home, &cx(48))),
        " Depleted Sat 10pm, resets Sun 5am

>Codex A       [59%]  59%  Sun 5am      4%/h
 Codex B       [39%]  39%  Sun 10am     1%/h
 Codex C       [88%]  88%  Sun 10am  sign in
 Codex D       [0%]   0%  Sun 1pm     empty
 Claude B      [43%]  43%  Mon 1pm      3%/h
 Claude A      [71%]  71%  Mon 7pm     <1%/h
 Claude C      [0%]   0%  Tue 11pm    empty
 Antigravity A [87%]  87%  Wed 9am    parked

  Add a login…    Settings"
    );
    // A phone has no room for bars.
    let phone = text(&part.lines(&home, &cx(37)));
    let row = "\n Antigravity A    87% Wed 9am   parked\n";
    assert!(phone.contains(row), "{phone}");
    assert!(phone.ends_with("\n\n  Add a login…    Settings"), "{phone}");
}

/// The curves in these rows, of the whole list or of a login.
fn curves(lines: &[Line]) -> usize {
    let pieces = lines
        .iter()
        .flat_map(|line| line.left.iter().chain(&line.right));
    pieces.filter(|p| matches!(p, Piece::Curve(_))).count()
}

#[test]
fn rows_to_spare_go_to_the_five_hours_and_then_to_the_curves() {
    let (part, mut home) = (Usage::default(), busy());
    home.usage.logins.truncate(2);
    let short = text(&part.lines(&home, &cx(48)));
    assert_eq!(text(&part.lines(&home, &tall(48, 8))), short);
    // The forecast, two rows and an empty one for each login, and the last row.
    for room in [9, 14] {
        assert_eq!(
            text(&part.lines(&home, &tall(48, room))),
            " Depleted Sat 10pm, resets Sun 5am

 Codex A       [59%]  59%  Sun 5am      4%/h
 5 hours                   48%  4:40pm

 Codex B       [39%]  39%  Sun 10am     1%/h
 5 hours                   92%  7:10pm

> Add a login…    Settings"
        );
    }
    // Then a curve of all logins has room, and in a wider column a small one for each.
    for (width, room, rows, each) in [(48, 15, 4, 0), (56, 15, 4, 2), (56, 60, 8, 2)] {
        let lines = part.lines(&home, &tall(width, room));
        assert_eq!(curves(&lines), rows + 2 * each);
        assert_eq!(lines.len(), 11 + rows, "with the names of the days");
        assert!(text(&lines).contains("Sun   Mon   Tue") || width == 48);
    }
}

#[test]
fn a_wide_column_has_the_curve_beside_the_logins() {
    let (mut part, home) = (Usage::default(), busy());
    let lines = part.lines(&home, &cx(92));
    assert_eq!(curves(&lines), 8, "a row for each login");
    assert_eq!(lines.len(), part.lines(&home, &cx(48)).len());
    let room = Some(60);
    assert_eq!(part.lines(&home, &Cx { room, ..cx(92) }), lines);
    // The first one has nothing at its left, and the days stand beside the last login.
    assert!(
        is_blank(&Line {
            right: Vec::new(),
            ..lines[1].clone()
        }) && curves(&lines[1..2]) == 1
    );
    assert!(lines[9].text().contains("parked") && lines[9].text().ends_with("Mon"));
    for line in &lines[1..10] {
        let left: usize = line.left.iter().map(Piece::width).sum();
        assert!(left <= usize::from(TABLE), "{}", line.text());
    }
    // An open login has the whole width for what it says.
    part.tap(&Tap("login codex-a".into()), &home, &cx(92));
    assert_eq!(curves(&part.lines(&home, &cx(92))), 0);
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
                from: None
            }))
        );
        part.tap(&login, &home, &pane);
    }
}

#[test]
fn a_login_that_stopped_says_why_and_until_when() {
    let says = |change: fn(&mut Login)| {
        let home = one(change);
        let login = &home.usage.logins[0];
        (last_word(login, NOW).0, summary(login, &cx(76)))
    };
    let check = |word: &str, sentence: &str, change: fn(&mut Login)| {
        assert_eq!(says(change), (word.to_owned(), sentence.to_owned()));
    };
    check("3%/h", "43% left, resets Mon 1pm", |_| {});
    check(
        "idle",
        "100% left, and the week starts at its first use",
        |login| {
            login.speed = Some(0);
            (login.windows[0].left, login.windows[0].resets) = (100, None);
        },
    );
    check(
        "missions",
        "43% left, resets Mon 1pm. Missions keep the last 10%, and a session uses it only \
         after you press Enter in it.",
        |login| login.state = LoginState::Kept,
    );
    check("empty", "Empty until Mon 1pm", |login| {
        login.state = LoginState::Empty;
        login.windows[0].left = 0;
    });
    check(
        "5h limit",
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
        "on hold",
        "On hold until Fri 9:20am: the release. 43% expires Mon 1pm.",
        |login| {
            login.state = LoginState::OnHold {
                until: Some(NOW + 18 * HOUR),
                reason: "the release.".into(),
            };
        },
    );
    check(
        "on hold",
        "On hold until you resume it. 43% expires Mon 1pm.",
        |login| {
            login.state = LoginState::OnHold {
                until: None,
                reason: String::new(),
            };
        },
    );
    check(
        "parked",
        "43% left, resets Mon 1pm. Claude allows one sign-in at a time, and another one is \
         active.",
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
fn a_speed_says_only_what_has_been_measured() {
    let mut home = one(|_| {});
    let mut says = |speed, usual_speed| {
        let login = &mut home.usage.logins[0];
        (login.speed, login.usual_speed) = (speed, usual_speed);
        let facts = text(&facts(&home.usage.logins[0], &home, false, 60, &cx(60)));
        let speed = facts
            .lines()
            .find_map(|line| line.trim().strip_prefix("Speed"));
        speed.map(|says| says.trim().to_owned())
    };
    assert_eq!(says(None, None), None, "a new login");
    let mut check = |speed, usual, words: &str| {
        assert_eq!(says(Some(speed), usual).as_deref(), Some(words));
    };
    check(0, None, "none in 3 hours");
    check(30, None, "3%/h over 3 hours");
    check(0, Some(0), "none in two days");
    check(0, Some(20), "none over 3 hours, 2%/h over two days");
}

#[test]
fn an_old_reading_shows_its_age_in_place_of_a_speed_and_a_forecast() {
    let mut home = one(|login| {
        login.week = Some(vapor_proto::home::Curve {
            read: NOW,
            step: HOUR,
            past: vec![430],
            ahead: vec![200, 0],
        });
        login.trouble = Some("Claude Code took over 20 seconds".into());
    });
    // A reading that failed changes nothing as long as the last one is new.
    let says = |home: &Home| summary(&home.usage.logins[0], &cx(76));
    let fresh = "43% left, resets Mon 1pm, empty about 5pm";
    assert_eq!(says(&home), fresh);
    let login = &mut home.usage.logins[0];
    login.read = Some(NOW - LATE);
    assert_eq!(says(&home), fresh);
    home.usage.logins[0].read = Some(NOW - 42 * 60);
    assert_eq!(
        says(&home),
        "43% left 42m ago, resets Mon 1pm. Claude Code took over 20 seconds."
    );
    let row = text(&Usage::default().lines(&home, &cx(48)));
    assert!(row.contains("43%  Mon 1pm   42m old\n"), "{row}");
}

#[test]
fn a_reset_that_waits_for_the_person_has_a_row_of_its_own() {
    let shown = |change: fn(&mut Login)| {
        let home = one(change);
        let lines = text(&Usage::default().lines(&home, &cx(48)));
        lines.lines().nth(3).unwrap().to_owned()
    };
    assert_eq!(shown(|_| {}), "", "Vapor claims this one, and it stays");
    assert_eq!(
        shown(|login| login.claim_by = Some(NOW + 18 * HOUR)),
        "   Free reset until Fri 9:20am",
        "Vapor claims this one soon"
    );
    assert_eq!(
        shown(|login| {
            login.claims_itself = false;
            login.claim_by = Some(NOW + 18 * HOUR);
        }),
        "   Free reset, use it by Fri 9:20am"
    );
    assert_eq!(
        shown(|login| {
            login.claims_itself = false;
            login.claim_by = Some(NOW + 44 * 60);
        }),
        "   Free reset, use it within 44m"
    );
    assert_eq!(
        shown(|login| (login.claims_itself, login.claim_by) = (false, None)),
        "   Free reset on offer"
    );
    let home = one(|login| {
        login.claims_itself = false;
        login.claim_by = Some(NOW + 18 * HOUR);
    });
    let phone = text(&Usage::default().lines(&home, &cx(26)));
    assert!(phone.contains("Free reset by Fri 9:20am\n"), "{phone}");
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
        ">Hold…, Read again, Claim a reset…, Sign in again…, Remove…"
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
        ">Make active…, Hold…, Read again, Claim a reset…, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| login.state = LoginState::Empty),
        ">Claim a reset…, Hold…, Read again, Sign in again…, Remove…"
    );
    assert_eq!(
        offers(|login| {
            login.read = Some(NOW - HOUR);
            (login.to_claim, login.sign_in_expires) = (0, None);
        }),
        ">Read again, Hold…, Remove…"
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
    assert_eq!(
        text(&part.lines(&home, &pane)),
        " Depleted Sat 10pm, resets Sun 5am

>Claude B      [43%]  43%  Mon 1pm      3%/h
   43% left, resets Mon 1pm
    Hold…    Read again    Claim a reset…    Sign in again…    Remove…

   5 hours     62% left, resets 5pm
   Fable week  empty, resets Mon 1pm
   Speed       3%/h over 3 hours, 2%/h over two days
   Free reset  1 until 3 Jan. Vapor claims it when this login is empty.
   Read        2m ago
   Sign-in     expires Tue 3pm
   Signed in   2d ago, by you

   ● Fix the flaky upload test  Opus high       2m
   ◆ Add rate limits to the public API  Opus high       3m

  Add a login…    Settings"
    );
    // Beside a preview, that says the rest, and the pane has room for what can be done.
    let beside = tall(48, 40);
    part.close();
    part.tap(&Tap("login claude-b".into()), &home, &beside);
    assert!(!part.open());
    let lines = part.lines(&home, &beside);
    let under: Vec<_> = lines.iter().filter(|line| line.indent == 2).collect();
    assert_eq!(under.len(), 2, "{}", text(&lines));
    assert!(under.iter().all(|line| line.text().contains("again")));
}

#[test]
fn a_hold_lasts_an_hour_until_the_morning_or_until_someone_ends_it() {
    let (mut part, home, pane) = (Usage::default(), one(|_| {}), cx(76));
    part.enter(From::Above, &home, &pane);
    let mut press = |codes: &[Code]| {
        let did = press(&mut part, &home, &pane, codes);
        (did, pills(&part, &home, &pane).join(", "))
    };
    let (_, shown) = press(&[Code::Enter, Code::Enter]);
    assert_eq!(shown, ">For an hour, Until Fri 9am, Until you resume it");
    let hold = |until| LoginAct::Hold { until };
    assert_eq!(act(press(&[Code::Enter]).0), hold(Some(NOW + HOUR)));
    let morning = NOW - 15 * HOUR - 20 * 60 + 33 * HOUR;
    assert_eq!(
        act(press(&[Code::Right, Code::Enter]).0),
        hold(Some(morning))
    );
    assert_eq!(
        act(press(&[Code::Right, Code::Right, Code::Enter]).0),
        hold(None)
    );
    // Left and Esc go back to the pill that asked.
    let (_, shown) = press(&[Code::Left, Code::Left, Code::Left]);
    assert!(shown.starts_with(">Hold…, Read again"), "{shown}");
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
        &[Code::Enter, Code::Right, Code::Right, Code::Enter],
    );
    let question = "Claim a reset? The week goes back to 100%, and the 43% that is left is gone.";
    assert!(shown(&part).contains(question), "{}", shown(&part));
    assert_eq!(pills(&part, &home, &pane), [">Claim it", "Not now"]);
    // The words have to be on screen for a moment before Enter counts.
    let lines = part.lines(&home, &pane);
    assert_eq!(lines.iter().filter(|line| line.asks).count(), 2);
    press(&mut part, &home, &pane, &[Code::Right, Code::Enter]);
    assert_eq!(pills(&part, &home, &pane)[0], ">Hold…");
    press(
        &mut part,
        &home,
        &pane,
        &[Code::Right, Code::Right, Code::Enter],
    );
    let claim = press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(act(claim), LoginAct::ClaimReset);
    assert_eq!(pills(&part, &home, &pane), [">Claiming…", "Not now"]);
    // The same request goes out once.
    assert_eq!(press(&mut part, &home, &pane, &[Code::Enter]), Did::Done);

    part.close();
    let to_the_last = [
        Code::Enter,
        Code::Right,
        Code::Right,
        Code::Right,
        Code::Right,
    ];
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
    for width in [40, 80, 120] {
        let says = |id: &str| row_about_files(id, &home, &cx(width));
        assert_eq!(says("claude-a"), "its own instructions and tools");
        assert_eq!(says("claude-b"), "the instructions and tools of Claude A");
        let alone = "its own instructions and tools. No session moves here or away.";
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
    let pane = cx(100);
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
    let question = "Keep Claude B separate? No session moves here or away then, and it gets its \
                    own instructions and tools back.";
    let separate = answer(&mut part, "Keep separate…", question, "Keep separate");
    assert_eq!(separate, ask("claude-b", LoginAct::KeepSeparate));
    // Afterwards the page says what changed.
    assert_eq!(
        part.reply_to(&separate, HomeReply::Done, &home, &pane),
        Did::Done
    );
    assert_eq!(part.step, Some(Step::Menu));

    let question = "Keep Claude A separate? No session moves here or away then, and Claude B \
                    gets its own instructions and tools back.";
    answer(
        &mut open("claude-a"),
        "Keep separate…",
        question,
        "Keep separate",
    );

    let mut part = open("claude-c");
    assert!(!pills(&part, &home, &pane).contains(&"Keep separate…".to_owned()));
    let question = "Use the instructions and tools of Claude A? Vapor keeps what Claude C has of \
                    its own in the folder before-sharing, and sessions can move here and away.";
    let share = answer(&mut part, "Share…", question, "Share");
    assert_eq!(share, ask("claude-c", LoginAct::Share));
}

#[test]
fn a_new_login_says_what_it_shares_with_one_thing_to_press() {
    let mut home = sharing(Files::Shared, Files::Shared);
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
        let rows = rows.skip_while(|row| !row.contains("Claude B")).skip(1);
        rows.take_while(|row| !row.contains("Claude A"))
            .collect::<Vec<_>>()
    };
    let line = "   Uses the instructions and tools of your first Claude login  Keep separate";
    assert_eq!(list(&home, 80), [line]);
    let phone = [
        "   Uses the instructions and tools of",
        "   your first Claude login",
        "",
        "    Keep separate",
    ];
    assert_eq!(list(&home, 40), phone);
    let mut part = Usage::default();
    let tap = Tap("separate claude-b".into());
    let request = asks(part.tap(&tap, &home, &cx(80)));
    let act = LoginAct::KeepSeparate;
    let id = "claude-b".to_owned();
    assert_eq!(request, HomeRequest::Login { id, act });
    the(&mut home, "claude-b").uses.as_mut().unwrap().files = Files::Separate;
    assert!(list(&home, 80).is_empty());
}

#[test]
fn a_session_starts_on_a_separate_login_from_its_page() {
    let home = sharing(Files::Separate, Files::Own);
    let mut part = Usage::default();
    part.tap(&Tap("login claude-b".into()), &home, &cx(76));
    assert_eq!(pills(&part, &home, &cx(76))[0], ">New session");
    let start = press(&mut part, &home, &cx(76), &[Code::Enter]);
    assert_eq!(start, Did::And(Then::StartOn("claude-b".into())));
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

#[test]
fn an_answer_closes_the_login_and_a_refusal_says_why() {
    let (mut part, home, pane) = (Usage::default(), one(|_| {}), cx(76));
    part.enter(From::Above, &home, &pane);
    let refused = HomeReply::Refused {
        why: Refusal::Failed,
        say: "That login is gone.".into(),
    };
    let hold = asks(press(&mut part, &home, &pane, &[Code::Enter; 3]));
    let say = Did::And(Then::Say("That login is gone.".into()));
    assert_eq!(part.reply_to(&hold, refused.clone(), &home, &pane), say);
    assert_eq!(
        pills(&part, &home, &pane)[0],
        ">Hold…",
        "the person can try again"
    );
    let hold = asks(press(&mut part, &home, &pane, &[Code::Enter; 2]));
    assert_eq!(
        part.reply_to(&hold, HomeReply::Done, &home, &pane),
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
    assert_eq!(last(&part, &home), "> Add a login…    Settings");
    press(&mut part, &home, &pane, &[Code::Enter]);
    assert_eq!(last(&part, &home), "> Claude    Codex    Antigravity");
    let add = asks(press(&mut part, &home, &pane, &[Code::Right, Code::Enter]));
    let client = Client::Codex;
    assert_eq!(add, HomeRequest::AddLogin { client });
    assert!(last(&part, &home).contains("Opening…"));
    assert_eq!(
        part.reply_to(&add, HomeReply::Done, &home, &pane),
        Did::Done
    );
    assert_eq!(last(&part, &home), "> Add a login…    Settings");

    // An earlier daemon has no settings to show.
    home.settings = Settings::default();
    assert_eq!(last(&part, &home), "> Add a login…");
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

fn set(setting: Setting, on: bool) -> HomeRequest {
    HomeRequest::Set {
        to: [(setting, on)].into(),
        quality: None,
        confirm: false,
    }
}

// [settings.now]
#[test]
fn the_settings_take_the_place_of_the_logins() {
    let (home, pane) = (busy(), cx(50));
    let mut part = settings(&home, &pane);
    // In a pane of 24 rows, each has one, and two sentences that nobody may miss.
    assert_eq!(
        text(&part.lines(&home, &pane)),
        " Model quality for new sessions
>(•) Best      Opus and Astra max, Neon xhigh.
 ( ) Balanced  Opus, Astra, and Neon at medium.

 Vapor does these without asking.
 [✓] Claim usage resets
 [✓] Approve routine permissions
     Pushes and deploys go through. Money,
     secrets, and big deletions need you.
 [✓] Continue incomplete turns
 [✓] Switch logins at usage limits
   [✓] Also switch to another client
 [✓] Summarize sessions
     Session text goes to Claude, Codex, or
     Antigravity, at most 20 cents a day.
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
    assert_eq!(foot(&part, &pane), "The models think as long as they can.");
    press(&mut part, &home, &pane, &[Code::Down, Code::Down]);
    assert_eq!(
        foot(&part, &pane),
        "Free ones only, never paid ones.  ↵ off"
    );
    // With more rows, the list has that sentence itself, and the last row goes on from there.
    let more = Cx { rows: 22, ..pane };
    assert!(text(&part.lines(&home, &more)).contains("\n     Free ones only, never paid ones.\n"));
    let then = "Claimed at a limit, or before they expire.  ↵ off";
    assert_eq!(foot(&part, &more), then);
    // The logins have neither.
    let logins = Usage::default();
    assert_eq!(logins.head(&home, &pane), None);
    assert_eq!(logins.foot(&home, &pane), Foot::default());
    // Esc and the heading go back to the pill that opened them.
    let back = |part: &Usage| {
        let lines = part.lines(&home, &pane);
        assert!(!part.open());
        let last = lines.iter().find(|line| line.marked).unwrap();
        let on = last.left.iter().find_map(|piece| match piece {
            Piece::Text { text, tone, .. } if *tone == Tone::On => Some(text.clone()),
            _ => None,
        });
        assert_eq!(on.as_deref(), Some(" Settings "));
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
    assert_eq!(listed(&part, &home)[7], "> [ ] Summarize sessions");
    let notice = lines
        .iter()
        .filter(|line| line.asks)
        .map(|line| line.text())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        notice.contains("Claude, Codex, or Antigravity, at most 20 cents a day."),
        "{notice}"
    );
    let on = asks(press(&mut part, &home, &pane, &[Code::Enter]));
    assert_eq!(on, set(Setting::SummarizeWithClaudeCodexAntigravity, true));
    part.reply_to(&on, HomeReply::Done, &home, &pane);
    assert_eq!(listed(&part, &home)[7], "> [✓] Summarize sessions");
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
    assert_eq!(row(&part, &home, 8), "> [✓] Renew sign-ins");

    // What the daemon says goes before what it said earlier.
    home.settings.rows[0].on = false;
    part.changed(&home, &pane);
    assert_eq!(row(&part, &home, 2), "[ ] Claim usage resets");

    // One of the qualities is always chosen, and only the other one has something to send.
    let quality = |quality| HomeRequest::Set {
        to: Default::default(),
        quality: Some(quality),
        confirm: false,
    };
    for code in [Code::Enter, Code::Char(' ')] {
        let mut part = settings(&home, &pane);
        assert_eq!(press(&mut part, &home, &pane, &[code]), Did::Done);
        let balanced = asks(press(&mut part, &home, &pane, &[Code::Down, code]));
        assert_eq!(balanced, quality(Quality::Balanced));
        part.reply_to(&balanced, HomeReply::Done, &home, &pane);
        assert_eq!(listed(&part, &home)[..2], ["( ) Best", "> (•) Balanced"]);
        let best = asks(press(&mut part, &home, &pane, &[Code::Up, code]));
        assert_eq!(best, quality(Quality::Best));
    }
    let tap = |tap: &str| settings(&home, &pane).tap(&Tap(tap.into()), &home, &pane);
    assert_eq!(asks(tap("balanced")), quality(Quality::Balanced));
    assert_eq!(tap("best"), Did::Done);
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
    let (first, last) = ("> (•) Best", "> [✓] Renew sign-ins");
    // An arrow too many doesn't leave them.
    assert_eq!(press(&mut part, &home, &pane, &[Code::Up]), Did::Done);
    assert_eq!(at(&part, &home), first);
    assert_eq!(press(&mut part, &home, &pane, &[Code::Down; 10]), Did::Done);
    assert_eq!(at(&part, &home), last);
    press(&mut part, &home, &pane, &[Code::Home]);
    assert_eq!(at(&part, &home), first);
    press(&mut part, &home, &pane, &[Code::End, Code::Up]);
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
    assert_eq!(at(&part, &home), "> [✓] Approve routine permissions");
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
    assert_eq!(shown.len(), 9);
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
        let part = settings(&home, cx);
        let lines = part.lines(&home, cx);
        let blank = lines.iter().filter(|line| is_blank(line)).count();
        (lines.len(), blank)
    };
    // One after the quality, one under the words above the switches, and one between them.
    let (all, close, short) = ((29, 8), (22, 1), (16, 1));
    let low = |rows: u16| Cx { rows, ..cx(48) };
    for (pane, shown) in [
        (low(60), all),
        (low(29), all),
        (low(28), close),
        (low(22), close),
        (low(21), short),
        // Beside other parts, all of the sentences show. The others give way first.
        (tall(48, 29), all),
        (tall(48, 28), close),
        (tall(48, 5), close),
    ] {
        assert_eq!(rows(&pane), shown, "{pane:?}");
    }
    // On a phone, each quality has space above it, too.
    assert_eq!(rows(&cx(37)).1, 10);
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
    // Another row closes what the last one showed.
    press(&mut part, &home, &pane, &[Code::Enter, Code::Down]);
    assert!(pills(&part, &home, &pane).is_empty() && part.open());
    press(&mut part, &home, &pane, &[Code::Esc]);
    assert!(!part.open());
    assert_eq!(press(&mut part, &home, &pane, &[Code::Esc]), Did::Pass);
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
    assert_eq!(pills(&part, &home, &pane).len(), 5);
    assert_eq!(act(tap(&mut part, "pill 1 claude-b")), LoginAct::ReadAgain);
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
            from: None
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
        rows[..5],
        [
            " Claude B  Max 20x",
            " 43% left, resets Mon 1pm, empty about Fri 3pm",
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
            " Speed       3%/h over 3 hours, 2%/h over two days",
            " Free reset  1 until 3 Jan. Vapor claims it when this login is empty.",
            " Read        2m ago",
            " Sign-in     expires Tue 3pm",
            " Signed in   2d ago, by you",
            "",
            " ● Fix the flaky upload test  Opus high       2m",
            " ◆ Add rate limits to the public API  Opus high       3m",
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
        room in proptest::option::of(8_u16..80),
    ) {
        let pane = Cx { room, ..cx(width) };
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
            prop_assert_eq!(marked, 1);
            if let (Some(room), None) = (room, &part.step) {
                let short = part.lines(home, &cx(width)).len();
                let rows = lines.len();
                prop_assert!(rows <= short.max(room.into()), "{rows} rows in {room}");
            }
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

    #[test]
    fn a_morning_is_at_nine_and_at_least_an_hour_away(
        now in NOW..NOW + WEEK,
        quarters in -48_i32..=56,
    ) {
        let utc_offset = quarters * 900;
        let at = morning(now, utc_offset);
        prop_assert!((now + HOUR..now + 25 * HOUR).contains(&at));
        let on_the_wall = at.cast_signed() + i64::from(utc_offset);
        prop_assert_eq!(on_the_wall.rem_euclid(86_400), 9 * 3_600);
    }
}
